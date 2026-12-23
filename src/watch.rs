use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, style, terminal};
use unicode_width::UnicodeWidthChar;

use crate::children;

const HELP: &str = "watch - run a command repeatedly and display its output\n\nUsage: watch [OPTION]... COMMAND [ARG]...\n\nThe command runs through wbash by default. Press q to quit, Space to run\nagain, or s to save the current display as a text file in a terminal.\n\n  -n, --interval SECONDS  wait between runs (default 2, minimum 0.1)\n  -t, --no-title          hide the header\n  -x, --exec              run an executable directly without shell expansion\n  -g, --chgexit           exit when the visible output changes\n  -q, --equexit CYCLES    exit after this many unchanged updates\n  -e, --errexit           stop on command failure and return its status\n  -d, --differences[=1]   highlight changed lines, or changes since the start\n  -f, --follow            append output instead of clearing the screen\n  -w, --no-wrap           truncate long lines\n  -p, --precise           include command time in the interval\n  -r, --no-rerun          do not run immediately when the terminal is resized\n  -b, --beep              beep when the command fails\n  -c, --color             allow ANSI color sequences in command output\n  -s, --shotsdir DIR      save text captures in DIR\n  -v, --version           display version information\n      --help              display this help\n\nWATCH_INTERVAL sets the default interval. With redirected output, frames are\nwritten as text. Use -g, -q or -e to make a noninteractive watch terminate.\n\nExamples\n  watch -n 1 'ps -e'\n  watch -d -n 2 'ls -l'\n  watch -t -q 2 -n 0.1 'echo ready'\n";

struct Options {
    interval: Duration,
    title: bool,
    direct: bool,
    changed: bool,
    unchanged: Option<usize>,
    errexit: bool,
    differences: bool,
    permanent: bool,
    follow: bool,
    wrap: bool,
    precise: bool,
    no_rerun: bool,
    beep: bool,
    color: bool,
    shots: PathBuf,
    command: Vec<OsString>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(2),
            title: true,
            direct: false,
            changed: false,
            unchanged: None,
            errexit: false,
            differences: false,
            permanent: false,
            follow: false,
            wrap: true,
            precise: false,
            no_rerun: false,
            beep: false,
            color: false,
            shots: PathBuf::from("."),
            command: Vec::new(),
        }
    }
}

pub fn watch(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    match parse(arguments) {
        Ok(None) => {
            let version = arguments
                .iter()
                .any(|argument| argument == "--version" || argument == "-v");
            let result = if version {
                writeln!(output, "watch (wbash) {}", env!("CARGO_PKG_VERSION"))
            } else {
                output.write_all(HELP.as_bytes())
            };
            i32::from(result.is_err())
        }
        Ok(Some(options)) => match run(&options, output) {
            Ok(status) => status,
            Err(error) => {
                let _ = writeln!(errors, "watch: {error}");
                1
            }
        },
        Err(error) => {
            let _ = writeln!(errors, "watch: {error}; try 'watch --help'");
            2
        }
    }
}

fn parse(arguments: &[OsString]) -> Result<Option<Options>, String> {
    let mut options = Options::default();
    if let Ok(interval) = std::env::var("WATCH_INTERVAL") {
        options.interval = interval_value(&interval)?;
    }
    let mut index = 0;
    while let Some(argument) = arguments.get(index) {
        let text = argument.to_str().ok_or("invalid option encoding")?;
        if text == "--" {
            index += 1;
            break;
        }
        if !text.starts_with('-') || text == "-" {
            break;
        }
        let mut value = None;
        let flags = if let Some(long) = text.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            value = attached;
            match name {
                "help" => "h",
                "version" => "v",
                "interval" => "n",
                "equexit" => "q",
                "shotsdir" => "s",
                "differences" => "d",
                "no-title" => "t",
                "exec" => "x",
                "chgexit" => "g",
                "errexit" => "e",
                "follow" => "f",
                "no-wrap" => "w",
                "precise" => "p",
                "no-rerun" => "r",
                "beep" => "b",
                "color" => "c",
                "no-color" => "C",
                _ => return Err(format!("unknown option '{text}'")),
            }
        } else {
            &text[1..]
        };
        let mut flags = flags.char_indices().peekable();
        while let Some((offset, flag)) = flags.next() {
            if matches!(flag, 'h' | 'v') {
                return Ok(None);
            }
            if matches!(flag, 'n' | 'q' | 's') {
                let rest = &flags_source(text, flag, offset)?;
                let argument = if let Some(value) = value {
                    value
                } else if !rest.is_empty() {
                    rest
                } else {
                    index += 1;
                    arguments
                        .get(index)
                        .and_then(|value| value.to_str())
                        .ok_or("option requires a value")?
                };
                match flag {
                    'n' => options.interval = interval_value(argument)?,
                    'q' => {
                        options.unchanged = Some(
                            argument
                                .parse::<usize>()
                                .map_err(|_| "invalid cycle count")?
                                .max(1),
                        )
                    }
                    's' => options.shots = PathBuf::from(argument),
                    _ => unreachable!(),
                }
                break;
            }
            if flag == 'd' {
                options.differences = true;
                options.permanent =
                    value.is_some() || !flags_source(text, flag, offset)?.is_empty();
                break;
            }
            if value.is_some() {
                return Err(format!("option '{text}' does not take a value"));
            }
            match flag {
                't' => options.title = false,
                'x' => options.direct = true,
                'g' => options.changed = true,
                'e' => options.errexit = true,
                'f' => options.follow = true,
                'w' => options.wrap = false,
                'p' => options.precise = true,
                'r' => options.no_rerun = true,
                'b' => options.beep = true,
                'c' => options.color = true,
                'C' => options.color = false,
                _ => return Err(format!("unknown option '-{flag}'")),
            }
            if flags.peek().is_none() && value.is_some() {
                return Err(format!("option '{text}' does not take a value"));
            }
        }
        index += 1;
    }
    if options.follow && (options.changed || options.unchanged.is_some() || options.differences) {
        return Err(
            "--follow cannot be combined with --differences, --chgexit or --equexit".into(),
        );
    }
    options.command = arguments[index..].to_vec();
    if options.command.is_empty() {
        return Err("missing command".into());
    }
    Ok(Some(options))
}

fn flags_source(text: &str, flag: char, offset: usize) -> Result<&str, String> {
    if text.starts_with("--") {
        return Ok("");
    }
    text.get(1 + offset + flag.len_utf8()..)
        .ok_or_else(|| "invalid option".into())
}

fn interval_value(text: &str) -> Result<Duration, String> {
    let seconds = text
        .replace(',', ".")
        .parse::<f64>()
        .map_err(|_| "invalid interval")?;
    if !seconds.is_finite() {
        return Err("invalid interval".into());
    }
    Ok(Duration::from_secs_f64(seconds.clamp(0.1, 2_678_400.0)))
}

struct TerminalMode(bool);

impl Drop for TerminalMode {
    fn drop(&mut self) {
        if self.0 {
            let _ = terminal::disable_raw_mode();
            let _ = execute!(io::stdout(), cursor::Show, style::ResetColor);
        }
    }
}

#[derive(Default)]
struct Controls {
    quit: bool,
    restart: bool,
    shot: bool,
    interrupt: bool,
}

impl Controls {
    fn poll(&mut self, interactive: bool, timeout: Duration, no_rerun: bool) -> io::Result<()> {
        if !interactive {
            std::thread::sleep(timeout);
            return Ok(());
        }
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.interrupt = true
                    }
                    KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
                    KeyCode::Char(' ') => self.restart = true,
                    KeyCode::Char('s') => self.shot = true,
                    _ => (),
                },
                Event::Resize(_, _) if !no_rerun => self.restart = true,
                _ => (),
            }
        }
        Ok(())
    }
}

fn run(options: &Options, mut output: &mut dyn Write) -> io::Result<i32> {
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    if interactive {
        terminal::enable_raw_mode()?;
        execute!(&mut output, cursor::Hide)?;
    }
    let _terminal = TerminalMode(interactive);
    let mut controls = Controls::default();
    let mut previous: Option<Vec<String>> = None;
    let mut changed_lines = std::collections::BTreeSet::new();
    let mut stable = 0;
    loop {
        let start = Instant::now();
        let (text, status) = run_command(options, interactive, &mut controls)?;
        if controls.interrupt {
            return Ok(130);
        }
        let (width, height) = if interactive {
            terminal::size().unwrap_or((80, 24))
        } else {
            (80, 24)
        };
        let height = if options.follow {
            usize::MAX
        } else {
            usize::from(height)
                .saturating_sub(if options.title { 2 } else { 0 })
                .max(1)
        };
        let lines = visible_lines(
            &text,
            usize::from(width).max(1),
            height,
            options.wrap,
            options.color && interactive,
        );
        let changed = previous.as_ref().is_some_and(|old| old != &lines);
        if changed {
            stable = 0;
            if let Some(old) = &previous {
                for (index, line) in lines.iter().enumerate() {
                    if old.get(index) != Some(line) {
                        changed_lines.insert(index);
                    }
                }
            }
        } else if previous.is_some() {
            stable += 1;
        }
        if interactive && !options.follow {
            execute!(
                &mut output,
                cursor::MoveTo(0, 0),
                terminal::Clear(terminal::ClearType::All)
            )?;
        }
        if options.title {
            let command = options
                .command
                .iter()
                .map(|part| part.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ");
            writeln!(
                output,
                "Every {:.1}s: {command}  [exit {status}]\r",
                options.interval.as_secs_f64()
            )?;
            write!(output, "\r\n")?;
        }
        for (index, line) in lines.iter().enumerate() {
            let highlight = interactive
                && options.differences
                && previous.is_some()
                && if options.permanent {
                    changed_lines.contains(&index)
                } else {
                    changed && previous.as_ref().and_then(|old| old.get(index)) != Some(line)
                };
            if highlight {
                execute!(&mut output, style::SetAttribute(style::Attribute::Reverse))?;
            }
            write!(output, "{line}\r\n")?;
            if highlight {
                execute!(&mut output, style::SetAttribute(style::Attribute::Reset))?;
            }
        }
        if options.beep && status != 0 && interactive {
            write!(output, "\x07")?;
        }
        output.flush()?;
        if controls.shot {
            save_shot(options, &lines)?;
            controls.shot = false;
        }
        if controls.quit
            || options.changed && changed
            || options.unchanged.is_some_and(|count| stable >= count)
        {
            return Ok(0);
        }
        if options.errexit && status != 0 {
            if interactive {
                while !controls.quit && !controls.interrupt {
                    controls.poll(true, Duration::from_millis(50), options.no_rerun)?;
                    if controls.restart || controls.shot {
                        break;
                    }
                }
            }
            return Ok(if controls.interrupt { 130 } else { status });
        }
        previous = Some(lines);
        let deadline = if options.precise {
            start + options.interval
        } else {
            Instant::now() + options.interval
        };
        while !controls.quit
            && !controls.restart
            && !controls.interrupt
            && Instant::now() < deadline
        {
            controls.poll(
                interactive,
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
                options.no_rerun,
            )?;
            if controls.shot {
                save_shot(options, previous.as_ref().unwrap())?;
                controls.shot = false;
            }
        }
        if controls.interrupt {
            return Ok(130);
        }
        if controls.quit {
            return Ok(0);
        }
        controls.restart = false;
    }
}

fn run_command(
    options: &Options,
    interactive: bool,
    controls: &mut Controls,
) -> io::Result<(String, i32)> {
    let (executable, arguments) = if options.direct {
        match crate::external::resolve(&options.command[0]) {
            Ok(path) => (path, options.command[1..].to_vec()),
            Err(error) => {
                return Ok((
                    format!("{}: {error}\n", options.command[0].to_string_lossy()),
                    127,
                ));
            }
        }
    } else {
        let command = options
            .command
            .iter()
            .map(|part| part.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        (
            std::env::current_exe()?,
            vec!["--wbash-run-command-string".into(), command.into()],
        )
    };
    let mut capture = tempfile::tempfile()?;
    let errors = capture.try_clone()?;
    #[cfg(windows)]
    let input = File::open("NUL")?;
    #[cfg(not(windows))]
    let input = File::open("/dev/null")?;
    let group = children::Group::new()?;
    let mut process = match group.spawn(
        &executable,
        &arguments,
        [Some(&input), Some(&capture), Some(&errors)],
    ) {
        Ok(process) => process,
        Err(error) => return Ok((format!("{}: {error}\n", executable.display()), 126)),
    };
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break status;
        }
        controls.poll(interactive, Duration::from_millis(20), options.no_rerun)?;
        if controls.interrupt {
            group.interrupt()?;
            return Ok((String::new(), 130));
        }
    };
    drop(errors);
    capture.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    capture.read_to_end(&mut bytes)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), status))
}

fn visible_lines(text: &str, width: usize, height: usize, wrap: bool, color: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut column = 0;
    let mut clipped = false;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if lines.len() >= height {
            break;
        }
        if character == '\x1b' {
            if characters.next_if_eq(&'[').is_some() {
                let mut sequence = String::from("\x1b[");
                for part in characters.by_ref() {
                    sequence.push(part);
                    if ('@'..='~').contains(&part) {
                        if color && part == 'm' && !clipped {
                            line.push_str(&sequence);
                        }
                        break;
                    }
                }
            } else if characters.next_if_eq(&']').is_some() {
                for part in characters.by_ref() {
                    if part == '\x07' {
                        break;
                    }
                }
            }
            continue;
        }
        if character == '\n' {
            lines.push(std::mem::take(&mut line));
            column = 0;
            clipped = false;
            continue;
        }
        if character == '\r' || character.is_control() && character != '\t' || clipped {
            continue;
        }
        let count = if character == '\t' {
            8 - column % 8
        } else {
            character.width().unwrap_or(0)
        };
        if column + count > width {
            if wrap {
                lines.push(std::mem::take(&mut line));
                column = 0;
            } else {
                clipped = true;
                continue;
            }
        }
        if character == '\t' {
            let count = count.min(width - column);
            line.extend(std::iter::repeat_n(' ', count));
            column += count;
        } else {
            line.push(character);
            column += count;
        }
    }
    if !line.is_empty() && lines.len() < height {
        lines.push(line);
    }
    lines
}

fn save_shot(options: &Options, lines: &[String]) -> io::Result<()> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut suffix = 0;
    loop {
        let path = options
            .shots
            .join(format!("watch-{timestamp}-{suffix}.txt"));
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => return writeln!(file, "{}", lines.join("\n")),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => suffix += 1,
            Err(error) => return Err(error),
        }
    }
}
