use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Print, SetAttribute};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{execute, queue};
use fancy_regex::Regex;
use unicode_width::UnicodeWidthChar;

use crate::files::windows_path;
use crate::regex_tools::compile_pattern;

pub fn less(arguments: std::vec::IntoIter<OsString>) -> i32 {
    run(arguments, false)
}

pub fn zless(arguments: std::vec::IntoIter<OsString>) -> i32 {
    run(arguments, true)
}

fn run(arguments: std::vec::IntoIter<OsString>, compressed: bool) -> i32 {
    let name = if compressed { "zless" } else { "less" };
    let mut options = Options::default();
    if let Some(settings) = std::env::var_os("LESS").and_then(|value| value.into_string().ok()) {
        let _ = options.parse(settings.split_whitespace().map(OsString::from));
    }
    let files = match options.parse(arguments.skip(1)) {
        Parse::Files(files) if files.is_empty() => vec!["-".into()],
        Parse::Files(files) => files,
        Parse::Help => {
            println!(
                "Usage: {name} [-eEFinNIsSX] [-z lines] [+line | +/pattern | +G] [file ...]\n\
                 Space/b       Next/previous page\n\
                 Enter/k       Next/previous line\n\
                 g/G           Start/end of input\n\
                 / or ?        Search forward or backward\n\
                 n/N           Repeat search forward or in reverse\n\
                 :n/:p         Next/previous file\n\
                 q             Quit"
            );
            return 0;
        }
        Parse::Version => {
            println!("{name} (wbash {})", env!("CARGO_PKG_VERSION"));
            return 0;
        }
    };
    let reader = if compressed { gzip_input } else { input };
    let stdout = io::stdout();
    let result = if stdout.is_terminal() {
        browse(&files, &options, stdout.lock(), reader)
    } else {
        copy(&files, &mut stdout.lock(), reader)
    };
    match result {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            eprintln!("{name}: {error}");
            1
        }
    }
}

pub fn zmore_console(files: &[OsString]) -> io::Result<()> {
    let options = Options {
        keep_screen: true,
        quit_if_one_screen: true,
        quit_at_end: true,
        ..Options::default()
    };
    browse(files, &options, io::stdout().lock(), gzip_input)
}

#[derive(Default)]
struct Options {
    number: bool,
    squeeze: bool,
    chop: bool,
    keep_screen: bool,
    quit_if_one_screen: bool,
    quit_at_end: bool,
    quit_on_second_end: bool,
    ignore_case: bool,
    smart_case: bool,
    page_size: Option<usize>,
    line: usize,
    pattern: Option<String>,
}

enum Parse {
    Files(Vec<OsString>),
    Help,
    Version,
}

impl Options {
    fn parse(&mut self, arguments: impl IntoIterator<Item = OsString>) -> Parse {
        let mut arguments = arguments.into_iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().unwrap_or_default();
            match text {
                "--" => return Parse::Files(arguments.collect()),
                "--help" | "-?" => return Parse::Help,
                "--version" | "-V" => return Parse::Version,
                "--LINE-NUMBERS" => self.number = true,
                "--squeeze-blank-lines" => self.squeeze = true,
                "--chop-long-lines" => self.chop = true,
                "--no-init" => self.keep_screen = true,
                "--quit-if-one-screen" => self.quit_if_one_screen = true,
                "--QUIT-AT-EOF" => self.quit_at_end = true,
                "--quit-at-eof" => self.quit_on_second_end = true,
                "--IGNORE-CASE" => self.ignore_case = true,
                "--ignore-case" => self.smart_case = true,
                "--line-numbers" => self.number = false,
                "+G" => self.line = usize::MAX,
                _ if text.starts_with("--") => {
                    let name = text[2..].split('=').next().unwrap_or_default();
                    eprintln!("There is no {name} option (\"less --help\" for help)");
                }
                _ if text.starts_with('-') && text.len() > 1 => {
                    for (position, flag) in text.char_indices().skip(1) {
                        match flag {
                            'N' => self.number = true,
                            'n' => self.number = false,
                            's' => self.squeeze = true,
                            'S' => self.chop = true,
                            'X' => self.keep_screen = true,
                            'F' => self.quit_if_one_screen = true,
                            'E' => self.quit_at_end = true,
                            'e' => self.quit_on_second_end = true,
                            'i' => self.smart_case = true,
                            'I' => self.ignore_case = true,
                            'z' => {
                                let value = &text[position + 1..];
                                let value = if value.is_empty() {
                                    arguments.next()
                                } else {
                                    Some(value.into())
                                };
                                self.page_size = value
                                    .as_deref()
                                    .and_then(OsStr::to_str)
                                    .and_then(|value| value.parse().ok())
                                    .filter(|size| *size > 0);
                                break;
                            }
                            _ => eprintln!("There is no -{flag} option (\"less --help\" for help)"),
                        }
                    }
                }
                _ if text.starts_with("+/") => self.pattern = Some(text[2..].to_owned()),
                _ if text.starts_with('+')
                    && let Ok(line) = text[1..].trim_end_matches('g').parse::<usize>() =>
                {
                    self.line = line.saturating_sub(1);
                }
                _ => return Parse::Files(std::iter::once(argument).chain(arguments).collect()),
            }
        }
        Parse::Files(Vec::new())
    }

    fn expression(&self, text: &str) -> Result<Regex, fancy_regex::Error> {
        let insensitive =
            self.ignore_case || (self.smart_case && !text.chars().any(char::is_uppercase));
        compile_pattern(text, true, insensitive)
    }
}

fn input(name: &OsStr) -> Option<Box<dyn BufRead>> {
    if name == "-" {
        if io::stdin().is_terminal() {
            eprintln!("Missing filename (\"less --help\" for help)");
            return None;
        }
        return Some(Box::new(BufReader::new(io::stdin())));
    }
    let path = windows_path(name);
    let label = name.to_string_lossy();
    match path.metadata().and_then(|metadata| {
        if metadata.is_dir() {
            Err(io::Error::from(io::ErrorKind::IsADirectory))
        } else {
            File::open(path)
        }
    }) {
        Ok(file) => Some(Box::new(BufReader::new(file))),
        Err(error) => {
            match error.kind() {
                io::ErrorKind::IsADirectory => eprintln!("{label} is a directory"),
                io::ErrorKind::NotFound => eprintln!("{label}: No such file or directory"),
                _ => eprintln!("{label}: {error}"),
            }
            None
        }
    }
}

type Input = fn(&OsStr) -> Option<Box<dyn BufRead>>;

fn gzip_input(name: &OsStr) -> Option<Box<dyn BufRead>> {
    if name == "-" && io::stdin().is_terminal() {
        eprintln!("Missing filename (\"zless --help\" for help)");
        return None;
    }
    let source: Box<dyn Read> = if name == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(input(name)?)
    };
    match crate::compression::decoder(source, true) {
        Ok(reader) => Some(Box::new(BufReader::new(reader))),
        Err(error) => {
            eprintln!("zless: {}: {error}", name.to_string_lossy());
            None
        }
    }
}

fn copy(files: &[OsString], output: &mut dyn Write, reader: Input) -> io::Result<()> {
    for file in files {
        if let Some(mut input) = reader(file) {
            io::copy(&mut input, output)?;
        }
    }
    Ok(())
}

struct Screen<Output: Write> {
    output: Output,
    active: bool,
    alternate: bool,
}

impl<Output: Write> Screen<Output> {
    fn enter(&mut self, height: usize) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        self.active = true;
        if self.alternate {
            execute!(self.output, EnterAlternateScreen)?;
        } else {
            write!(self.output, "{}", "\r\n".repeat(height))?;
        }
        execute!(self.output, Hide)
    }
}

impl<Output: Write> Drop for Screen<Output> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let _ = execute!(self.output, SetAttribute(Attribute::Reset), Show);
        if self.alternate {
            let _ = execute!(self.output, LeaveAlternateScreen);
        } else {
            let _ = write!(self.output, "\r\n");
            let _ = self.output.flush();
        }
        let _ = terminal::disable_raw_mode();
    }
}

struct Document {
    reader: Box<dyn BufRead>,
    lines: Vec<Vec<u8>>,
    eof: bool,
    view: (Position, usize),
}

impl Document {
    fn new(reader: Box<dyn BufRead>) -> Self {
        Self {
            reader,
            lines: Vec::new(),
            eof: false,
            view: (Position::default(), 0),
        }
    }

    fn read_through(&mut self, index: usize) -> io::Result<()> {
        while self.lines.len() <= index && !self.eof {
            let mut line = Vec::new();
            if self.reader.read_until(b'\n', &mut line)? == 0 {
                self.eof = true;
                break;
            }
            if line.last() == Some(&b'\n') {
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
            }
            self.lines.push(line);
        }
        Ok(())
    }

    fn search(
        &mut self,
        expression: &Regex,
        start: usize,
        reverse: bool,
    ) -> io::Result<Option<usize>> {
        if reverse {
            for index in (0..start.min(self.lines.len())).rev() {
                if expression
                    .is_match(self.lines[index].as_slice())
                    .map_err(io::Error::other)?
                {
                    return Ok(Some(index));
                }
            }
            return Ok(None);
        }
        for index in start.. {
            self.read_through(index)?;
            let Some(line) = self.lines.get(index) else {
                break;
            };
            if expression
                .is_match(line.as_slice())
                .map_err(io::Error::other)?
            {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    line: usize,
    part: usize,
}

#[derive(Clone, Copy)]
struct Layout<'a> {
    options: &'a Options,
    width: usize,
    height: usize,
    shift: usize,
}

impl Layout<'_> {
    fn rows(self, line: &[u8], index: usize) -> Vec<String> {
        let mut rows = Vec::new();
        let mut row = if self.options.number {
            format!("{:>7} ", index + 1)
        } else {
            String::new()
        };
        let mut column = row.len();
        let mut data_column = 0;
        let mut clipped = false;
        let mut display = String::new();
        for character in String::from_utf8_lossy(line).chars() {
            match character {
                '\t' => {
                    let spaces = 8 - data_column % 8;
                    display.extend(std::iter::repeat_n(' ', spaces));
                    data_column += spaces;
                }
                '\0'..='\x1f' => {
                    display.push('^');
                    display.push(char::from(character as u8 + b'@'));
                    data_column += 2;
                }
                '\x7f' => {
                    display.push_str("^?");
                    data_column += 2;
                }
                character if character.is_control() => {
                    display.push('�');
                    data_column += 1;
                }
                character => {
                    display.push(character);
                    data_column += character.width().unwrap_or(0);
                }
            }
        }
        data_column = 0;
        for character in display.chars() {
            let columns = character.width().unwrap_or(0);
            if data_column < self.shift {
                data_column += columns;
                continue;
            }
            if column + columns > self.width {
                if self.options.chop {
                    clipped = true;
                    break;
                }
                rows.push(std::mem::take(&mut row));
                column = 0;
            }
            row.push(character);
            column += columns;
        }
        if clipped {
            while column >= self.width {
                let Some(character) = row.pop() else { break };
                column = column.saturating_sub(character.width().unwrap_or(0));
            }
            row.push('>');
        }
        rows.push(row);
        rows
    }

    fn hidden(self, lines: &[Vec<u8>], index: usize) -> bool {
        self.options.squeeze && index > 0 && lines[index].is_empty() && lines[index - 1].is_empty()
    }

    fn page(self, document: &mut Document, start: Position) -> io::Result<Vec<(Position, String)>> {
        let mut page = Vec::new();
        for index in start.line.. {
            document.read_through(index)?;
            let Some(line) = document.lines.get(index) else {
                break;
            };
            if self.hidden(&document.lines, index) {
                continue;
            }
            let skip = if index == start.line { start.part } else { 0 };
            for (part, row) in self.rows(line, index).into_iter().enumerate().skip(skip) {
                page.push((Position { line: index, part }, row));
                if page.len() > self.height {
                    return Ok(page);
                }
            }
        }
        Ok(page)
    }

    fn back(self, document: &Document, mut start: Position, count: usize) -> Position {
        for _ in 0..count {
            if start.part != 0 {
                start.part -= 1;
            } else if start.line != 0 {
                start.line -= 1;
                while self.hidden(&document.lines, start.line) {
                    start.line -= 1;
                }
                start.part = self.rows(&document.lines[start.line], start.line).len() - 1;
            } else {
                break;
            }
        }
        start
    }

    fn end(self, document: &Document) -> Position {
        self.back(
            document,
            Position {
                line: document.lines.len(),
                part: 0,
            },
            self.height,
        )
    }
}

fn browse(
    files: &[OsString],
    options: &Options,
    output: impl Write,
    reader: Input,
) -> io::Result<()> {
    let mut documents = (0..files.len()).map(|_| None).collect::<Vec<_>>();
    let Some(mut index) = open(files, &mut documents, 0..files.len(), reader) else {
        return Ok(());
    };
    let mut position = Position {
        line: options.line,
        part: 0,
    };
    let mut search = options
        .pattern
        .as_ref()
        .and_then(|pattern| options.expression(pattern).ok())
        .map(|expression| (expression, false));
    if let Some((expression, _)) = &search
        && let Some(found) = documents[index]
            .as_mut()
            .unwrap()
            .search(expression, 0, false)?
    {
        position.line = found;
    }

    let mut screen = Screen {
        output,
        active: false,
        alternate: !options.keep_screen,
    };
    let mut shift = 0;
    let mut prompt: Option<(bool, String)> = None;
    let mut message = None;
    let mut colon = false;
    let mut at_end = false;
    loop {
        let (width, height) = terminal::size()?;
        let layout = Layout {
            options,
            width: usize::from(width).saturating_sub(1).max(2),
            height: usize::from(height).saturating_sub(1).max(1),
            shift,
        };
        let step = options
            .page_size
            .unwrap_or(layout.height)
            .min(layout.height);
        let document = documents[index].as_mut().unwrap();
        if position.line == usize::MAX {
            document.read_through(usize::MAX)?;
            position = layout.end(document);
        }
        let mut page = layout.page(document, position)?;
        if position.line >= document.lines.len() && position.line != 0 {
            position = layout.end(document);
            page = layout.page(document, position)?;
        }
        let eof = page.len() <= layout.height;
        if options.quit_if_one_screen
            && files.len() == 1
            && !screen.active
            && eof
            && position == Position::default()
        {
            for (_, row) in page {
                writeln!(screen.output, "{row}")?;
            }
            return Ok(());
        }
        if !screen.active {
            screen.enter(layout.height + 1)?;
        }
        let label = if files[index] == "-" {
            "(stdin)".into()
        } else {
            files[index].to_string_lossy()
        };
        let status = match (&prompt, message.take()) {
            (Some((reverse, text)), _) => format!("{}{text}", if *reverse { "?" } else { "/" }),
            (_, Some(message)) => message,
            _ if colon => ":".to_owned(),
            _ if eof => format!("{label} (END)"),
            _ => format!("{label}  line {}", position.line + 1),
        };
        draw(&mut screen.output, layout, &page, &status)?;
        if options.quit_at_end && eof && index + 1 == files.len() {
            break;
        }
        let Event::Key(key) = event::read()? else {
            position.part = 0;
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if let Some((reverse, text)) = &mut prompt {
            match key.code {
                KeyCode::Esc => prompt = None,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Enter => {
                    let result = options.expression(text);
                    let reverse = *reverse;
                    prompt = None;
                    match result {
                        Ok(expression) => {
                            locate(document, &expression, reverse, &mut position, &mut message)?;
                            search = Some((expression, reverse));
                        }
                        Err(error) => message = Some(format!("Invalid pattern: {error}")),
                    }
                }
                KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    text.push(character);
                }
                _ => (),
            }
            continue;
        }
        if std::mem::take(&mut colon) {
            document.view = (position, shift);
            let next = match key.code {
                KeyCode::Char('n') => open(files, &mut documents, index + 1..files.len(), reader),
                KeyCode::Char('p') => open(files, &mut documents, (0..index).rev(), reader),
                KeyCode::Char('q') => break,
                _ => None,
            };
            if let Some(next) = next {
                index = next;
                (position, shift) = documents[next].as_ref().unwrap().view;
                at_end = false;
            } else {
                message = Some("No other file".to_owned());
            }
            continue;
        }
        match key.code {
            KeyCode::Char('q' | 'Q') => break,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
            KeyCode::Char(':') => colon = true,
            KeyCode::Char('/' | '?') => {
                prompt = Some((key.code == KeyCode::Char('?'), String::new()))
            }
            KeyCode::Char('n' | 'N') => {
                if let Some((expression, reverse)) = &search {
                    locate(
                        document,
                        expression,
                        *reverse ^ (key.code == KeyCode::Char('N')),
                        &mut position,
                        &mut message,
                    )?;
                } else {
                    message = Some("No previous regular expression".to_owned());
                }
            }
            KeyCode::Home | KeyCode::Char('g' | '<') => position = Position::default(),
            KeyCode::End | KeyCode::Char('G' | '>') => {
                document.read_through(usize::MAX)?;
                position = layout.end(document);
            }
            KeyCode::Up | KeyCode::Char('k' | 'y') => position = layout.back(document, position, 1),
            KeyCode::PageUp | KeyCode::Char('b' | 'w') => {
                position = layout.back(document, position, step)
            }
            KeyCode::Left if options.chop => shift = shift.saturating_sub(layout.width / 2),
            KeyCode::Right if options.chop => shift = shift.saturating_add(layout.width / 2),
            KeyCode::Down | KeyCode::Enter | KeyCode::Char('j') => {
                if let Some((next, _)) = page.get(1) {
                    position = *next;
                }
            }
            KeyCode::PageDown | KeyCode::Char(' ' | 'f' | 'z') => {
                if let Some((next, _)) = page.get(step) {
                    position = *next;
                } else if options.quit_on_second_end && at_end {
                    break;
                }
            }
            _ => (),
        }
        at_end = eof;
    }
    Ok(())
}

fn open(
    files: &[OsString],
    documents: &mut [Option<Document>],
    indexes: impl Iterator<Item = usize>,
    reader: Input,
) -> Option<usize> {
    for index in indexes {
        if documents[index].is_none() {
            documents[index] = reader(&files[index]).map(Document::new);
        }
        if documents[index].is_some() {
            return Some(index);
        }
    }
    None
}

fn locate(
    document: &mut Document,
    expression: &Regex,
    reverse: bool,
    position: &mut Position,
    message: &mut Option<String>,
) -> io::Result<()> {
    let start = position.line + usize::from(!reverse);
    match document.search(expression, start, reverse)? {
        Some(line) => *position = Position { line, part: 0 },
        None => *message = Some("Pattern not found".to_owned()),
    }
    Ok(())
}

fn draw(
    output: &mut impl Write,
    layout: Layout<'_>,
    page: &[(Position, String)],
    status: &str,
) -> io::Result<()> {
    for index in 0..layout.height {
        let row = page.get(index).map_or("~", |(_, row)| row.as_str());
        queue!(
            output,
            MoveTo(0, index as u16),
            Clear(ClearType::CurrentLine),
            Print(row)
        )?;
    }
    let mut remaining = layout.width;
    let status: String = status
        .chars()
        .filter(|character| !character.is_control())
        .take_while(|character| {
            let width = character.width().unwrap_or(0);
            if width > remaining {
                return false;
            }
            remaining -= width;
            true
        })
        .collect();
    queue!(
        output,
        MoveTo(0, layout.height as u16),
        Clear(ClearType::CurrentLine),
        SetAttribute(Attribute::Reverse),
        Print(status),
        SetAttribute(Attribute::Reset)
    )?;
    output.flush()
}
