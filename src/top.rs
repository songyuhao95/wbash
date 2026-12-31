use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};
use unicode_width::UnicodeWidthChar;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::GetSystemTimes;

use crate::ps;

const HELP: &str = "top - monitor Windows processes and system resource usage\n\nUsage: top [OPTION]...\n\n  -b, --batch                  write frames to standard output\n  -n, --iterations COUNT       stop after COUNT frames\n  -d, --delay SECONDS          wait between frames (default 3)\n  -p, --pid LIST               show comma-separated process IDs\n  -o, --sort-override FIELD    sort by a field such as %CPU, %MEM, PID or TIME+\n  -O, --list-fields            list available sort fields\n  -c                           show full command lines when accessible\n  -i                           hide processes with zero sampled CPU use\n  -w, --width [COLUMNS]        set the output width\n      --help                   display this help\n      --version                display version information\n\nIn the interactive view, q quits, Space refreshes, P/M/T/N sort by CPU,\nmemory, CPU time or PID, and c/i toggle command lines and idle processes.\nWindows does not expose Linux task states or all procps fields. CPU use is\nmeasured between frames. The first frame uses the process lifetime average.\n\nExamples\n  top\n  top -b -n 1 -p 1234\n  top -b -n 3 -d 1 -o %MEM\n";

const FIELDS: &str = "%CPU %MEM PID PPID TIME+ RES VIRT PR nTH COMMAND";

#[derive(Clone, Copy)]
enum Field {
    Cpu,
    Memory,
    Pid,
    Parent,
    Time,
    Resident,
    Virtual,
    Priority,
    Threads,
    Command,
}

impl Field {
    fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_uppercase().as_str() {
            "%CPU" | "CPU" => Some(Self::Cpu),
            "%MEM" | "MEM" => Some(Self::Memory),
            "PID" => Some(Self::Pid),
            "PPID" => Some(Self::Parent),
            "TIME+" | "TIME" => Some(Self::Time),
            "RES" => Some(Self::Resident),
            "VIRT" => Some(Self::Virtual),
            "PR" => Some(Self::Priority),
            "NTH" => Some(Self::Threads),
            "COMMAND" | "CMD" => Some(Self::Command),
            _ => None,
        }
    }
}

struct Options {
    batch: bool,
    iterations: Option<usize>,
    delay: Duration,
    pids: BTreeSet<u32>,
    sort: Field,
    ascending: bool,
    command: bool,
    hide_idle: bool,
    width: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            batch: false,
            iterations: None,
            delay: Duration::from_secs(3),
            pids: BTreeSet::new(),
            sort: Field::Cpu,
            ascending: false,
            command: false,
            hide_idle: false,
            width: None,
        }
    }
}

enum Request {
    Help,
    Version,
    Fields,
    Run(Options),
}

pub fn top(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let request = match parse(arguments) {
        Ok(request) => request,
        Err(error) => {
            let _ = writeln!(errors, "top: {error}; try 'top --help'");
            return 2;
        }
    };
    let result = match request {
        Request::Help => output.write_all(HELP.as_bytes()),
        Request::Version => writeln!(output, "top (wbash) {}", env!("CARGO_PKG_VERSION")),
        Request::Fields => writeln!(output, "{FIELDS}"),
        Request::Run(options) => display(options, output),
    };
    match result {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "top: {error}");
            1
        }
    }
}

fn parse(arguments: &[OsString]) -> Result<Request, String> {
    let arguments = arguments
        .iter()
        .map(|argument| argument.to_str().ok_or("invalid option encoding"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut options = Options::default();
    let mut index = 0;
    while let Some(&argument) = arguments.get(index) {
        let (flags, attached) = if let Some(long) = argument.strip_prefix("--") {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            let flag = match name {
                "help" => "h",
                "version" => "v",
                "batch" => "b",
                "iterations" => "n",
                "delay" => "d",
                "pid" => "p",
                "sort-override" => "o",
                "list-fields" => "O",
                "width" => "w",
                _ => return Err(format!("unknown option '{argument}'")),
            };
            (flag, value)
        } else if let Some(short) = argument.strip_prefix('-') {
            (short, None)
        } else {
            return Err(format!("unexpected operand '{argument}'"));
        };
        if flags.is_empty() {
            return Err(format!("unexpected argument '{argument}'"));
        }
        let mut flags = flags.char_indices().peekable();
        while let Some((offset, flag)) = flags.next() {
            match flag {
                'h' => return Ok(Request::Help),
                'v' => return Ok(Request::Version),
                'O' => return Ok(Request::Fields),
                'b' => options.batch = true,
                'c' => options.command = true,
                'i' => options.hide_idle = true,
                'n' | 'd' | 'p' | 'o' | 'w' => {
                    let rest = &flags_source(argument, offset, flag);
                    let value = if let Some(value) = attached {
                        Some(value)
                    } else if !rest.is_empty() {
                        Some(*rest)
                    } else if flag == 'w'
                        && !arguments.get(index + 1).is_some_and(|next| {
                            next.chars().all(|character| character.is_ascii_digit())
                        })
                    {
                        None
                    } else {
                        index += 1;
                        Some(*arguments.get(index).ok_or("option requires a value")?)
                    };
                    match flag {
                        'n' => {
                            let count = value
                                .unwrap()
                                .parse::<usize>()
                                .map_err(|_| "invalid iteration count")?;
                            if count == 0 {
                                return Err("iteration count must be positive".into());
                            }
                            options.iterations = Some(count);
                        }
                        'd' => {
                            let seconds =
                                value.unwrap().parse::<f64>().map_err(|_| "invalid delay")?;
                            if !seconds.is_finite() || seconds < 0.0 {
                                return Err("invalid delay".into());
                            }
                            options.delay = Duration::from_secs_f64(seconds.clamp(0.1, 86_400.0));
                        }
                        'p' => {
                            for pid in value.unwrap().split(',') {
                                options.pids.insert(
                                    pid.parse().map_err(|_| format!("invalid PID '{pid}'"))?,
                                );
                            }
                        }
                        'o' => {
                            let value = value.unwrap();
                            options.ascending = value.starts_with('+');
                            let field = value.trim_start_matches(['+', '-']);
                            options.sort = Field::parse(field)
                                .ok_or_else(|| format!("unknown field '{field}'"))?;
                        }
                        'w' => {
                            let width = value
                                .map_or(Ok(512), str::parse::<usize>)
                                .map_err(|_| "invalid width")?;
                            if width == 0 {
                                return Err("width must be positive".into());
                            }
                            options.width = Some(width.min(4096));
                        }
                        _ => unreachable!(),
                    }
                    break;
                }
                _ => return Err(format!("unknown option '-{flag}'")),
            }
            if attached.is_some() && flags.peek().is_none() {
                return Err(format!("option '{argument}' does not take a value"));
            }
        }
        index += 1;
    }
    Ok(Request::Run(options))
}

fn flags_source(argument: &str, offset: usize, flag: char) -> &str {
    if argument.starts_with("--") {
        ""
    } else {
        &argument[1 + offset + flag.len_utf8()..]
    }
}

#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    kernel: u64,
    user: u64,
}

fn cpu_times() -> io::Result<CpuTimes> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Ok(CpuTimes {
        idle: ticks(idle),
        kernel: ticks(kernel),
        user: ticks(user),
    })
}

fn memory() -> io::Result<MEMORYSTATUSEX> {
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut memory) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(memory)
    }
}

struct Row {
    process: ps::Process,
    cpu: f64,
    memory: f64,
}

struct Sampler {
    processes: BTreeMap<(u32, u64), u64>,
    cpu: Option<CpuTimes>,
    time: Option<Instant>,
}

impl Sampler {
    fn new() -> Self {
        Self {
            processes: BTreeMap::new(),
            cpu: None,
            time: None,
        }
    }

    fn sample(
        &mut self,
        options: &Options,
    ) -> io::Result<(Vec<Row>, usize, CpuTimes, MEMORYSTATUSEX)> {
        let now = Instant::now();
        let cpu = cpu_times()?;
        let delta = self.cpu.map_or(cpu, |previous| CpuTimes {
            idle: cpu.idle.saturating_sub(previous.idle),
            kernel: cpu.kernel.saturating_sub(previous.kernel),
            user: cpu.user.saturating_sub(previous.user),
        });
        let memory = memory()?;
        let processes = ps::snapshot()?;
        let total = processes.len();
        let elapsed = self.time.map(|time| now.duration_since(time).as_secs_f64());
        let filetime = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            / 100
            + 116_444_736_000_000_000;
        let mut current = BTreeMap::new();
        let mut rows = Vec::new();
        for process in processes {
            let key = (process.pid, process.created);
            current.insert(key, process.cpu_ticks);
            let cpu = match (elapsed, self.processes.get(&key)) {
                (Some(elapsed), Some(previous)) => {
                    process.cpu_ticks.saturating_sub(*previous) as f64
                        / 10_000_000.0
                        / elapsed.max(0.001)
                        * 100.0
                }
                _ if process.created != 0 => {
                    let age =
                        filetime.saturating_sub(u128::from(process.created)) as f64 / 10_000_000.0;
                    process.cpu_ticks as f64 / 10_000_000.0 / age.max(0.001) * 100.0
                }
                _ => 0.0,
            };
            if !options.pids.is_empty() && !options.pids.contains(&process.pid)
                || options.hide_idle && cpu < 0.05
            {
                continue;
            }
            let memory = process.rss as f64 / memory.ullTotalPhys.max(1) as f64 * 100.0;
            rows.push(Row {
                process,
                cpu,
                memory,
            });
        }
        self.processes = current;
        self.cpu = Some(cpu);
        self.time = Some(now);
        rows.sort_by(|left, right| {
            let order = match options.sort {
                Field::Cpu => left.cpu.total_cmp(&right.cpu),
                Field::Memory => left.memory.total_cmp(&right.memory),
                Field::Pid => left.process.pid.cmp(&right.process.pid),
                Field::Parent => left.process.ppid.cmp(&right.process.ppid),
                Field::Time => left.process.cpu_ticks.cmp(&right.process.cpu_ticks),
                Field::Resident => left.process.rss.cmp(&right.process.rss),
                Field::Virtual => left.process.vsz.cmp(&right.process.vsz),
                Field::Priority => left.process.priority.cmp(&right.process.priority),
                Field::Threads => left.process.threads.cmp(&right.process.threads),
                Field::Command => left
                    .process
                    .comm
                    .to_lowercase()
                    .cmp(&right.process.comm.to_lowercase()),
            };
            let order = if options.ascending {
                order
            } else {
                order.reverse()
            };
            order.then_with(|| left.process.pid.cmp(&right.process.pid))
        });
        Ok((rows, total, delta, memory))
    }
}

struct TerminalMode(bool);

impl Drop for TerminalMode {
    fn drop(&mut self) {
        if self.0 {
            let _ = terminal::disable_raw_mode();
            let _ = execute!(io::stdout(), cursor::Show);
        }
    }
}

fn display(mut options: Options, mut output: &mut dyn Write) -> io::Result<()> {
    let interactive = !options.batch && io::stdin().is_terminal() && io::stdout().is_terminal();
    if !interactive && !options.batch && options.iterations.is_none() {
        options.iterations = Some(1);
    }
    if interactive {
        terminal::enable_raw_mode()?;
    }
    let _terminal = TerminalMode(interactive);
    if interactive {
        execute!(&mut output, cursor::Hide)?;
    }
    let mut sampler = Sampler::new();
    let mut count = 0;
    loop {
        let (rows, total, cpu, memory) = sampler.sample(&options)?;
        let (width, height) = if interactive {
            terminal::size().unwrap_or((120, 30))
        } else {
            (512, u16::MAX)
        };
        let width = options.width.unwrap_or(usize::from(width));
        if interactive {
            execute!(
                &mut output,
                cursor::MoveTo(0, 0),
                terminal::Clear(terminal::ClearType::All)
            )?;
        }
        let newline = if interactive { "\r\n" } else { "\n" };
        let uptime = unsafe { GetTickCount64() } / 1000;
        let clock = jiff::Zoned::now().strftime("%H:%M:%S");
        let total_ticks = cpu.kernel.saturating_add(cpu.user).max(1) as f64;
        let user = cpu.user as f64 / total_ticks * 100.0;
        let idle = cpu.idle as f64 / total_ticks * 100.0;
        let system = cpu.kernel.saturating_sub(cpu.idle) as f64 / total_ticks * 100.0;
        let frame = [
            format!(
                "top - {clock} up {}:{:02}:{:02}, {} tasks",
                uptime / 3600,
                uptime % 3600 / 60,
                uptime % 60,
                total
            ),
            format!("%Cpu(s): {user:.1} us, {system:.1} sy, {idle:.1} id"),
            format!(
                "MiB Mem: {:.1} total, {:.1} free, {:.1} used",
                memory.ullTotalPhys as f64 / 1_048_576.0,
                memory.ullAvailPhys as f64 / 1_048_576.0,
                memory.ullTotalPhys.saturating_sub(memory.ullAvailPhys) as f64 / 1_048_576.0
            ),
            String::new(),
            "    PID    PPID  PR   nTH      VIRT       RES  %CPU  %MEM      TIME+ COMMAND".into(),
        ];
        for line in frame {
            write!(output, "{}{newline}", truncate(&line, width))?;
        }
        let limit = if interactive {
            usize::from(height).saturating_sub(5)
        } else {
            usize::MAX
        };
        for row in rows.iter().take(limit) {
            let process = &row.process;
            let ticks = process.cpu_ticks / 100_000;
            let command = if options.command {
                ps::command_line(process.pid).unwrap_or_else(|| process.command.clone())
            } else {
                process.comm.clone()
            };
            let line = format!(
                "{:>7} {:>7} {:>3} {:>5} {:>9} {:>9} {:>5.1} {:>5.1} {:>5}:{:02}.{:02} {}",
                process.pid,
                process.ppid,
                process.priority,
                process.threads,
                process.vsz / 1024,
                process.rss / 1024,
                row.cpu,
                row.memory,
                ticks / 6000,
                ticks / 100 % 60,
                ticks % 100,
                command
            );
            write!(output, "{}{newline}", truncate(&line, width))?;
        }
        output.flush()?;
        count += 1;
        if options.iterations.is_some_and(|limit| count >= limit) {
            return Ok(());
        }
        let deadline = Instant::now() + options.delay;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            if !interactive {
                std::thread::sleep(remaining);
                break;
            }
            if event::poll(remaining)? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            return Ok(());
                        }
                        KeyCode::Char('P') => {
                            options.sort = Field::Cpu;
                            options.ascending = false;
                        }
                        KeyCode::Char('M') => {
                            options.sort = Field::Memory;
                            options.ascending = false;
                        }
                        KeyCode::Char('T') => {
                            options.sort = Field::Time;
                            options.ascending = false;
                        }
                        KeyCode::Char('N') => {
                            options.sort = Field::Pid;
                            options.ascending = true;
                        }
                        KeyCode::Char('c') => options.command = !options.command,
                        KeyCode::Char('i') => options.hide_idle = !options.hide_idle,
                        _ => (),
                    },
                    _ => (),
                }
                break;
            }
        }
    }
}

fn truncate(text: &str, width: usize) -> String {
    let mut result = String::new();
    let mut columns = 0;
    for character in text.chars() {
        if character.is_control() {
            continue;
        }
        let count = character.width().unwrap_or(0);
        if columns + count > width {
            break;
        }
        result.push(character);
        columns += count;
    }
    result
}
