use std::collections::BTreeSet;
use std::ffi::OsString;
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::mem::{align_of, size_of};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};

const DEFAULT_FIELDS: &[&str] = &["pid", "ppid", "thcount", "etime", "time", "comm"];
const FULL_FIELDS: &[&str] = &["pid", "ppid", "thcount", "etime", "time", "command"];

#[derive(Default)]
struct Options {
    fields: Vec<String>,
    pids: Option<BTreeSet<u32>>,
    ppids: Option<BTreeSet<u32>>,
    names: Option<Vec<String>>,
    header: bool,
    sort: Option<String>,
    reverse: bool,
}

pub(crate) struct Process {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    pub(crate) threads: u32,
    pub(crate) session: u32,
    pub(crate) priority: i32,
    pub(crate) comm: String,
    pub(crate) command: String,
    pub(crate) created: u64,
    pub(crate) cpu_ticks: u64,
    pub(crate) rss: u64,
    pub(crate) vsz: u64,
}

pub fn ps(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let options = match parse_options(arguments) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "ps: {message}");
            return 1;
        }
    };
    let fields = if options.fields.is_empty() {
        DEFAULT_FIELDS
            .iter()
            .map(|field| (*field).to_owned())
            .collect()
    } else {
        options.fields.clone()
    };
    let labels: Vec<String> = fields
        .iter()
        .map(|field| field_label(field))
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    if labels.len() != fields.len() {
        let unknown = fields
            .iter()
            .find(|field| field_label(field).is_none())
            .map_or("", String::as_str);
        let _ = writeln!(
            errors,
            "ps: unknown user-defined format specifier \"{unknown}\""
        );
        return 1;
    }
    let mut processes = match snapshot() {
        Ok(processes) => processes,
        Err(error) => {
            let _ = writeln!(errors, "ps: {error}");
            return 1;
        }
    };
    if let Some(pids) = &options.pids {
        processes.retain(|process| pids.contains(&process.pid));
    }
    if let Some(ppids) = &options.ppids {
        processes.retain(|process| ppids.contains(&process.ppid));
    }
    if let Some(names) = &options.names {
        processes.retain(|process| {
            names.iter().any(|name| {
                process.comm.eq_ignore_ascii_case(name)
                    || process
                        .comm
                        .strip_suffix(".exe")
                        .is_some_and(|stem| stem.eq_ignore_ascii_case(name))
            })
        });
    }
    let sort_key = options.sort.as_deref().unwrap_or("pid");
    let sort_text = |process: &Process| -> String {
        match sort_key {
            "comm" => process.comm.to_ascii_lowercase(),
            "command" => process.command.to_ascii_lowercase(),
            _ => String::new(),
        }
    };
    let sort_number = |process: &Process| -> u64 {
        match sort_key {
            "pid" => u64::from(process.pid),
            "ppid" => u64::from(process.ppid),
            "thcount" | "nlwp" => u64::from(process.threads),
            "pri" => process.priority.unsigned_abs() as u64,
            "time" => process.cpu_ticks,
            "etime" => process.created,
            "sid" | "sess" | "session" => u64::from(process.session),
            "rss" => process.rss,
            "vsz" => process.vsz,
            _ => u64::from(process.pid),
        }
    };
    processes.sort_by(|left, right| {
        if matches!(sort_key, "comm" | "command") {
            sort_text(left)
                .cmp(&sort_text(right))
                .then_with(|| left.pid.cmp(&right.pid))
        } else {
            sort_number(left)
                .cmp(&sort_number(right))
                .then_with(|| left.pid.cmp(&right.pid))
        }
    });
    if options.reverse {
        processes.reverse();
    }
    let mut rows = Vec::with_capacity(processes.len() + 1);
    if options.header {
        rows.push(labels);
    }
    for process in &processes {
        rows.push(
            fields
                .iter()
                .map(|field| field_value(process, field))
                .collect::<Vec<_>>(),
        );
    }
    let columns = fields.len();
    let mut widths = vec![0usize; columns];
    for row in &rows {
        for (index, value) in row.iter().enumerate() {
            widths[index] = widths[index].max(value.chars().count());
        }
    }
    for row in &rows {
        for (index, value) in row.iter().enumerate() {
            if index + 1 == columns {
                let _ = writeln!(output, "{value}");
            } else {
                let numeric = matches!(
                    fields[index].as_str(),
                    "pid"
                        | "ppid"
                        | "thcount"
                        | "nlwp"
                        | "pri"
                        | "ses"
                        | "sess"
                        | "sid"
                        | "session"
                        | "rss"
                        | "vsz"
                );
                if numeric {
                    let _ = write!(output, "{value:>width$}  ", width = widths[index]);
                } else {
                    let _ = write!(output, "{value:<width$}  ", width = widths[index]);
                }
            }
        }
    }
    0
}

fn parse_options(arguments: &[OsString]) -> Result<Options, String> {
    let mut options = Options {
        header: true,
        ..Options::default()
    };
    let arguments: Vec<String> = arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let mut index = 0;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        if argument == "--" {
            break;
        }
        if argument == "aux" || argument == "ax" || argument == "axu" || argument == "auxw" {
            index += 1;
            continue;
        }
        if let Some(value) = argument.strip_prefix("--pid=") {
            options.pids = Some(parse_pids(value)?);
            index += 1;
            continue;
        }
        if let Some(value) = argument.strip_prefix("--ppid=") {
            options.ppids = Some(parse_pids(value)?);
            index += 1;
            continue;
        }
        if argument == "--ppid" {
            index += 1;
            let value = arguments
                .get(index)
                .ok_or_else(|| "option '--ppid' requires an argument".to_owned())?;
            options.ppids = Some(parse_pids(value)?);
            index += 1;
            continue;
        }
        if let Some(value) = argument.strip_prefix("--format=") {
            set_format(&mut options, value, false)?;
            index += 1;
            continue;
        }
        if let Some(value) = argument.strip_prefix("--sort=") {
            set_sort(&mut options, value)?;
            index += 1;
            continue;
        }
        if argument == "--sort" {
            index += 1;
            let value = arguments
                .get(index)
                .ok_or_else(|| "option '--sort' requires an argument".to_owned())?;
            set_sort(&mut options, value)?;
            index += 1;
            continue;
        }
        if argument == "--reverse" {
            options.reverse = true;
            index += 1;
            continue;
        }
        if argument == "--no-headers" || argument == "--no-header" {
            options.header = false;
            index += 1;
            continue;
        }
        if argument == "--help" {
            return Err(
                "usage: ps [-efhr] [-p pidlist] [--ppid pidlist] [-C command] [-o format] [--sort key]"
                    .to_owned(),
            );
        }
        if !argument.starts_with('-') || argument == "-" {
            index += 1;
            continue;
        }
        let mut flags = argument[1..].chars().peekable();
        while let Some(flag) = flags.next() {
            match flag {
                'e' | 'E' | 'A' | 'a' | 'u' | 'x' | 'w' | 'W' => {}
                'f' => set_format(&mut options, &FULL_FIELDS.join(","), false)?,
                'h' => options.header = false,
                'r' => options.reverse = true,
                'p' | 'q' | 'C' | 'o' => {
                    let attached: String = flags.collect();
                    let value = if attached.is_empty() {
                        index += 1;
                        arguments
                            .get(index)
                            .cloned()
                            .ok_or_else(|| format!("option requires an argument -- '{flag}'"))?
                    } else {
                        attached
                    };
                    match flag {
                        'p' | 'q' => options.pids = Some(parse_pids(&value)?),
                        'C' => {
                            options.names = Some(
                                value
                                    .split(',')
                                    .map(str::trim)
                                    .filter(|name| !name.is_empty())
                                    .map(str::to_owned)
                                    .collect(),
                            );
                        }
                        'o' => set_format(&mut options, &value, false)?,
                        _ => {}
                    }
                    break;
                }
                other => return Err(format!("unknown option -- '{other}'")),
            }
        }
        index += 1;
    }
    Ok(options)
}

fn parse_pids(value: &str) -> Result<BTreeSet<u32>, String> {
    value
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<u32>()
                .map_err(|_| format!("invalid process id: {part}"))
        })
        .collect()
}

fn set_format(
    options: &mut Options,
    specification: &str,
    force_header: bool,
) -> Result<(), String> {
    let mut fields = Vec::new();
    for raw in specification
        .split([',', ' ', '\t'])
        .filter(|part| !part.is_empty())
    {
        let (name, suppress_header) = raw
            .strip_suffix('=')
            .map_or((raw, false), |name| (name, true));
        let normalized = match name {
            "cmd" | "args" | "arg" => "command",
            "ucmd" | "ucomm" | "fname" => "comm",
            "nlwp" => "thcount",
            "etimes" => "etime",
            "cputime" | "cputimes" => "time",
            other => other,
        };
        if field_label(normalized).is_none() {
            return Err(format!("unknown user-defined format specifier \"{name}\""));
        }
        if suppress_header {
            options.header = false;
        }
        fields.push(normalized.to_owned());
    }
    if fields.is_empty() {
        return Err("format specification is empty".to_owned());
    }
    if force_header {
        options.header = true;
    }
    options.fields = fields;
    Ok(())
}

fn set_sort(options: &mut Options, specification: &str) -> Result<(), String> {
    let (reverse, key) = specification
        .strip_prefix('-')
        .map_or((false, specification), |key| (true, key));
    let normalized = match key {
        "cmd" | "args" | "arg" => "command",
        "ucmd" | "ucomm" | "fname" => "comm",
        "nlwp" => "thcount",
        other => other,
    };
    if !matches!(
        normalized,
        "pid"
            | "ppid"
            | "sid"
            | "sess"
            | "session"
            | "rss"
            | "vsz"
            | "thcount"
            | "pri"
            | "comm"
            | "command"
            | "etime"
            | "time"
    ) {
        return Err(format!("unknown sort key: {key}"));
    }
    if reverse {
        options.reverse = true;
    }
    options.sort = Some(normalized.to_owned());
    Ok(())
}

fn field_label(field: &str) -> Option<String> {
    Some(
        match field {
            "pid" => "PID",
            "ppid" => "PPID",
            "thcount" | "nlwp" => "NLWP",
            "pri" => "PRI",
            "comm" => "COMMAND",
            "command" => "COMMAND",
            "etime" => "ELAPSED",
            "time" => "TIME",
            "sid" | "sess" | "session" => "SESS",
            "rss" => "RSS",
            "vsz" => "VSZ",
            _ => return None,
        }
        .to_owned(),
    )
}

fn field_value(process: &Process, field: &str) -> String {
    match field {
        "pid" => process.pid.to_string(),
        "ppid" => process.ppid.to_string(),
        "thcount" | "nlwp" => process.threads.to_string(),
        "pri" => process.priority.to_string(),
        "comm" => process.comm.clone(),
        "command" => process.command.clone(),
        "etime" => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs());
            let created = unix_seconds(process.created);
            format_elapsed(now.saturating_sub(created))
        }
        "time" => format_cpu(process.cpu_ticks / 10_000_000),
        "sid" | "sess" | "session" => process.session.to_string(),
        "rss" => (process.rss / 1024).to_string(),
        "vsz" => (process.vsz / 1024).to_string(),
        _ => String::new(),
    }
}

fn unix_seconds(filetime: u64) -> u64 {
    filetime
        .saturating_div(10_000_000)
        .saturating_sub(11_644_473_600)
}

fn format_elapsed(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = seconds % 86_400 / 3600;
    let minutes = seconds % 3600 / 60;
    let seconds = seconds % 60;
    if days > 0 {
        format!("{days}-{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    }
}

fn format_cpu(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = seconds % 3600 / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

pub(crate) fn snapshot() -> io::Result<Vec<Process>> {
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    if unsafe { Process32FirstW(handle.as_raw_handle(), &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut processes = Vec::new();
    loop {
        let end = entry
            .szExeFile
            .iter()
            .position(|character| *character == 0)
            .unwrap_or(entry.szExeFile.len());
        let comm = String::from_utf16_lossy(&entry.szExeFile[..end]);
        let (command, created, cpu_ticks, rss, vsz) = process_details(entry.th32ProcessID, &comm);
        let mut session = 0u32;
        unsafe {
            ProcessIdToSessionId(entry.th32ProcessID, &mut session);
        }
        processes.push(Process {
            pid: entry.th32ProcessID,
            ppid: entry.th32ParentProcessID,
            threads: entry.cntThreads,
            session,
            priority: entry.pcPriClassBase,
            comm,
            command,
            created,
            cpu_ticks,
            rss,
            vsz,
        });
        if unsafe { Process32NextW(handle.as_raw_handle(), &mut entry) } == 0 {
            break;
        }
    }
    Ok(processes)
}

type QueryProcessInformation =
    unsafe extern "system" fn(HANDLE, i32, *mut c_void, u32, *mut u32) -> i32;

fn query_process_information() -> Option<QueryProcessInformation> {
    static QUERY: OnceLock<Option<QueryProcessInformation>> = OnceLock::new();
    *QUERY.get_or_init(|| {
        let module_name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
        let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        let address =
            unsafe { GetProcAddress(module, c"NtQueryInformationProcess".as_ptr().cast()) }?;
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryProcessInformation>(
                address,
            )
        })
    })
}

pub(crate) fn command_line(pid: u32) -> Option<String> {
    const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;
    const MAX_INFORMATION_SIZE: u32 = 1 << 20;
    let query = query_process_information()?;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut length = 0;
    unsafe {
        query(
            handle.as_raw_handle(),
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut length,
        );
    }
    if !(size_of::<UNICODE_STRING>() as u32..=MAX_INFORMATION_SIZE).contains(&length) {
        return None;
    }
    let mut buffer = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    let status = unsafe {
        query(
            handle.as_raw_handle(),
            PROCESS_COMMAND_LINE_INFORMATION,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    };
    if status < 0 {
        return None;
    }
    let value = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
    let start = buffer.as_ptr() as usize;
    let end = start.checked_add(buffer.len() * size_of::<usize>())?;
    let text_start = value.Buffer as usize;
    let text_end = text_start.checked_add(value.Length as usize)?;
    if value.Length % 2 != 0
        || text_start < start
        || text_end > end
        || !text_start.is_multiple_of(align_of::<u16>())
    {
        return None;
    }
    let text = unsafe { std::slice::from_raw_parts(value.Buffer, value.Length as usize / 2) };
    Some(String::from_utf16_lossy(text))
}

pub(crate) fn signal_process(process: &Process, signal: u32) -> io::Result<()> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            0,
            process.pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut created = windows_sys::Win32::Foundation::FILETIME::default();
    let mut exited = windows_sys::Win32::Foundation::FILETIME::default();
    let mut kernel = windows_sys::Win32::Foundation::FILETIME::default();
    let mut user = windows_sys::Win32::Foundation::FILETIME::default();
    if unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let creation_time =
        (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    if process.created == 0 || process.created != creation_time {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "process has exited",
        ));
    }
    if signal != 0 && unsafe { TerminateProcess(handle.as_raw_handle(), 128 + signal) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn process_details(pid: u32, comm: &str) -> (String, u64, u64, u64, u64) {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return (comm.to_owned(), 0, 0, 0, 0);
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut path_buffer = [0u16; 32_768];
    let mut path_length = path_buffer.len() as u32;
    let command = if unsafe {
        QueryFullProcessImageNameW(
            handle.as_raw_handle(),
            0,
            path_buffer.as_mut_ptr(),
            &mut path_length,
        )
    } != 0
    {
        String::from_utf16_lossy(&path_buffer[..path_length as usize])
    } else {
        comm.to_owned()
    };
    let mut created = windows_sys::Win32::Foundation::FILETIME::default();
    let mut exited = windows_sys::Win32::Foundation::FILETIME::default();
    let mut kernel = windows_sys::Win32::Foundation::FILETIME::default();
    let mut user = windows_sys::Win32::Foundation::FILETIME::default();
    let (created, cpu_ticks) = if unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } != 0
    {
        let ticks = |time: windows_sys::Win32::Foundation::FILETIME| -> u64 {
            (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
        };
        (ticks(created), ticks(kernel).saturating_add(ticks(user)))
    } else {
        (0, 0)
    };
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    let (rss, vsz) = if unsafe {
        GetProcessMemoryInfo(
            handle.as_raw_handle(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    } != 0
    {
        (
            counters.WorkingSetSize as u64,
            counters.PagefileUsage as u64,
        )
    } else {
        (0, 0)
    };
    (command, created, cpu_ticks, rss, vsz)
}
