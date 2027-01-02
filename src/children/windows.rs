use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_NO_DATA,
    ERROR_PIPE_CONNECTED, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_TYPE_UNKNOWN, GetFileType, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    GetConsoleCP, GetNumberOfConsoleInputEvents, GetStdHandle, INPUT_RECORD, KEY_EVENT,
    LEFT_CTRL_PRESSED, RIGHT_CTRL_PRESSED, ReadConsoleInputW, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    PeekNamedPipe,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, CreateEventW, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetCurrentProcessId, GetCurrentThread, GetExitCodeProcess, GetProcessTimes, INFINITE,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    ResetEvent, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, SetEvent,
    TerminateProcess, UpdateProcThreadAttribute, WaitForMultipleObjects, WaitForSingleObject,
};

static INTERRUPT: OnceLock<OwnedHandle> = OnceLock::new();
static IGNORE_CONSOLE_INTERRUPTS: AtomicBool = AtomicBool::new(false);
static CONSOLE_SIGNAL: AtomicU64 = AtomicU64::new(2);
const DESCRIPTORS_PREFIX: &str = "--wbash-inherited-descriptors=";

static PROCESS_SUBSTITUTION_PIPE_ID: AtomicU64 = AtomicU64::new(0);

#[cfg(not(test))]
fn signals_pending() -> bool {
    crate::children::signals::signals_pending()
}

#[cfg(test)]
fn signals_pending() -> bool {
    false
}

#[cfg(not(test))]
fn child_completion_pending() -> bool {
    crate::children::child_completion_pending()
}

#[cfg(test)]
fn child_completion_pending() -> bool {
    false
}

#[cfg(not(test))]
fn notify_child_completion() {
    crate::children::notify_child_completion();
}

#[cfg(test)]
fn notify_child_completion() {}

pub fn parent_process_id(pid: u32) -> Option<u32> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return None;
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
        return None;
    }
    loop {
        if entry.th32ProcessID == pid {
            return Some(entry.th32ParentProcessID);
        }
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            return None;
        }
    }
}

#[cfg(not(test))]
fn process_tree() -> io::Result<Vec<(u32, u32)>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
        return Ok(Vec::new());
    }
    let mut processes = Vec::new();
    loop {
        processes.push((entry.th32ProcessID, entry.th32ParentProcessID));
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            break;
        }
    }
    Ok(processes)
}

#[cfg(not(test))]
fn add_descendant_process_ids(ids: &mut BTreeSet<u32>) -> io::Result<()> {
    let processes = process_tree()?;
    let mut changed = true;
    while changed {
        changed = false;
        for &(pid, parent) in &processes {
            if ids.contains(&parent) && ids.insert(pid) {
                changed = true;
            }
        }
    }
    Ok(())
}

pub struct ProcessSubstitutionPipe {
    path: OsString,
    server: File,
    connected: std::sync::Arc<AtomicBool>,
    cancellation: ProcessSubstitutionCancellation,
}

#[derive(Clone)]
pub struct ProcessSubstitutionCancellation {
    cancelled: std::sync::Arc<AtomicBool>,
    thread: std::sync::Arc<Mutex<Option<OwnedHandle>>>,
}

impl ProcessSubstitutionCancellation {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Ok(thread) = self.thread.lock()
            && let Some(thread) = thread.as_ref()
        {
            let _ = unsafe { CancelSynchronousIo(thread.as_raw_handle()) };
        }
    }
}

pub struct ForegroundInput {
    child: File,
    source: InputSource,
    writer: File,
    suspend: std::sync::Arc<AtomicBool>,
    forwarder: Option<Forwarder>,
}

enum InputSource {
    Console(File),
    Pipe(File),
}

struct Forwarder {
    stop: std::sync::Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl ForegroundInput {
    fn new(child: File, source: InputSource, writer: File) -> Self {
        Self {
            child,
            source,
            writer,
            suspend: std::sync::Arc::new(AtomicBool::new(false)),
            forwarder: None,
        }
    }

    pub fn child(&self) -> &File {
        &self.child
    }

    pub fn activate(&mut self) -> io::Result<()> {
        if self.forwarder.is_some() {
            return Ok(());
        }
        let source = self.source.try_clone()?;
        let mut writer = self.writer.try_clone()?;
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let suspend = self.suspend.clone();
        let thread = std::thread::Builder::new()
            .name("wbash-foreground-input".to_owned())
            .spawn(move || {
                let mut buffer = [0u8; 4096];
                let mut pending_surrogate = None;
                loop {
                    if thread_stop.load(Ordering::Acquire) || suspend.load(Ordering::Acquire) {
                        break;
                    }
                    match forward_input(
                        &source,
                        &mut writer,
                        &mut buffer,
                        &suspend,
                        &mut pending_surrogate,
                    ) {
                        Ok(true) => {}
                        Ok(false) => std::thread::sleep(Duration::from_millis(5)),
                        Err(_) => break,
                    }
                }
            })?;
        self.forwarder = Some(Forwarder { stop, thread });
        Ok(())
    }

    pub fn deactivate(&mut self) {
        let Some(forwarder) = self.forwarder.take() else {
            return;
        };
        forwarder.stop.store(true, Ordering::Release);
        let _ = forwarder.thread.join();
    }

    pub fn take_suspend_request(&self) -> bool {
        self.suspend.swap(false, Ordering::AcqRel)
    }
}

impl Drop for ForegroundInput {
    fn drop(&mut self) {
        self.deactivate();
    }
}

pub fn create_foreground_input() -> io::Result<Option<ForegroundInput>> {
    if let Ok(console) = File::options().read(true).write(true).open("CONIN$") {
        let (reader, writer) = std::io::pipe()?;
        let child = File::from(<std::io::PipeReader as Into<OwnedHandle>>::into(reader));
        let writer = File::from(<std::io::PipeWriter as Into<OwnedHandle>>::into(writer));
        return Ok(Some(ForegroundInput::new(
            child,
            InputSource::Console(console),
            writer,
        )));
    }
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if input.is_null()
        || input == INVALID_HANDLE_VALUE
        || unsafe { GetFileType(input) } != windows_sys::Win32::Storage::FileSystem::FILE_TYPE_PIPE
    {
        return Ok(None);
    }
    let source = File::from(duplicate_inheritable(input)?);
    let (reader, writer) = std::io::pipe()?;
    let child = File::from(<std::io::PipeReader as Into<OwnedHandle>>::into(reader));
    let writer = File::from(<std::io::PipeWriter as Into<OwnedHandle>>::into(writer));
    Ok(Some(ForegroundInput::new(
        child,
        InputSource::Pipe(source),
        writer,
    )))
}

impl InputSource {
    fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::Console(file) => Ok(Self::Console(file.try_clone()?)),
            Self::Pipe(file) => Ok(Self::Pipe(file.try_clone()?)),
        }
    }
}

fn forward_input(
    source: &InputSource,
    writer: &mut File,
    buffer: &mut [u8],
    suspend: &AtomicBool,
    pending_surrogate: &mut Option<u16>,
) -> io::Result<bool> {
    match source {
        InputSource::Pipe(input) => {
            let Some(count) = peek_pipe_bytes(input.as_raw_handle(), buffer)? else {
                return Ok(false);
            };
            if count == 0 {
                return Ok(false);
            }
            let read_length = buffer[..count]
                .iter()
                .position(|byte| *byte == 0x1a)
                .map_or(count, |position| position + 1);
            let mut input = input.try_clone()?;
            let count = input.read(&mut buffer[..read_length])?;
            if count == 0 {
                return Ok(false);
            }
            if let Some(position) = buffer[..count].iter().position(|byte| *byte == 0x1a) {
                if position != 0 {
                    writer.write_all(&buffer[..position])?;
                }
                suspend.store(true, Ordering::Release);
                return Ok(true);
            }
            writer.write_all(&buffer[..count])?;
            Ok(true)
        }
        InputSource::Console(input) => {
            let mut available = 0;
            if unsafe { GetNumberOfConsoleInputEvents(input.as_raw_handle(), &mut available) } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if available == 0 {
                return Ok(false);
            }
            let mut record = INPUT_RECORD::default();
            let mut count = 0;
            if unsafe { ReadConsoleInputW(input.as_raw_handle(), &mut record, 1, &mut count) } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if count == 0 || u32::from(record.EventType) != KEY_EVENT {
                return Ok(true);
            }
            let key = unsafe { record.Event.KeyEvent };
            let character = unsafe { key.uChar.UnicodeChar };
            let surrogate = (0xd800..=0xdfff).contains(&character);
            if (key.bKeyDown == 0) != surrogate {
                return Ok(true);
            }
            let control = key.dwControlKeyState & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
            if character == 0x1a || (control && key.wVirtualKeyCode == u16::from(b'Z')) {
                suspend.store(true, Ordering::Release);
                return Ok(true);
            }
            if character == 0 {
                return Ok(true);
            }
            for character in decode_console_unit(character, pending_surrogate)
                .into_iter()
                .flatten()
            {
                let character = if character == '\r' { '\n' } else { character };
                let encoded = character.encode_utf8(buffer);
                for _ in 0..key.wRepeatCount.max(1) {
                    writer.write_all(encoded.as_bytes())?;
                }
            }
            Ok(true)
        }
    }
}

pub(crate) fn decode_console_unit(unit: u16, pending: &mut Option<u16>) -> [Option<char>; 2] {
    let previous = pending.take();
    if (0xd800..=0xdbff).contains(&unit) {
        *pending = Some(unit);
        return [previous.map(|_| '\u{fffd}'), None];
    }
    if (0xdc00..=0xdfff).contains(&unit) {
        let character = previous.and_then(|high| {
            char::from_u32(0x10000 + ((u32::from(high) - 0xd800) << 10) + u32::from(unit) - 0xdc00)
        });
        return [Some(character.unwrap_or('\u{fffd}')), None];
    }
    [
        previous.map(|_| '\u{fffd}'),
        char::from_u32(u32::from(unit)),
    ]
}

fn peek_pipe_bytes(input: HANDLE, buffer: &mut [u8]) -> io::Result<Option<usize>> {
    let mut count = 0;
    let mut available = 0;
    if unsafe {
        PeekNamedPipe(
            input,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut count,
            &mut available,
            null_mut(),
        )
    } != 0
    {
        Ok(Some(count as usize))
    } else {
        let error = io::Error::last_os_error();
        if error.raw_os_error()
            == Some(windows_sys::Win32::Foundation::ERROR_INVALID_FUNCTION as i32)
        {
            Ok(None)
        } else {
            Err(error)
        }
    }
}

impl ProcessSubstitutionPipe {
    pub fn new(server_writes: bool) -> io::Result<Self> {
        let id = PROCESS_SUBSTITUTION_PIPE_ID.fetch_add(1, Ordering::Relaxed);
        let name = format!(r"\\.\pipe\wbash-{}-{id}", unsafe { GetCurrentProcessId() });
        let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
        let access = if server_writes {
            PIPE_ACCESS_OUTBOUND
        } else {
            PIPE_ACCESS_INBOUND
        };
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                access,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                65_536,
                65_536,
                0,
                null(),
            )
        };
        Ok(Self {
            path: name.into(),
            server: File::from(owned(handle)?),
            connected: std::sync::Arc::new(AtomicBool::new(false)),
            cancellation: ProcessSubstitutionCancellation {
                cancelled: std::sync::Arc::new(AtomicBool::new(false)),
                thread: std::sync::Arc::new(Mutex::new(None)),
            },
        })
    }

    pub fn path(&self) -> &OsStr {
        &self.path
    }

    pub fn server_clone(&self) -> io::Result<File> {
        self.server.try_clone()
    }

    pub fn connection_state(&self) -> std::sync::Arc<AtomicBool> {
        self.connected.clone()
    }

    pub fn connection_cancellation(&self) -> ProcessSubstitutionCancellation {
        self.cancellation.clone()
    }

    pub fn connect(self) -> io::Result<()> {
        let connection = duplicate_handle(self.server.as_raw_handle())?;
        let thread = duplicate_handle(unsafe { GetCurrentThread() })?;
        *self
            .cancellation
            .thread
            .lock()
            .map_err(|_| io::Error::other("process substitution cancellation lock poisoned"))? =
            Some(thread);
        let result = unsafe { ConnectNamedPipe(connection.as_raw_handle(), null_mut()) };
        if self.cancellation.cancelled.load(Ordering::Acquire) {
            let _ = unsafe { CancelSynchronousIo(GetCurrentThread()) };
        }
        if result != 0 {
            self.connected.store(true, Ordering::Release);
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if self.cancellation.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "process substitution connection cancelled",
            ));
        }
        if matches!(
            error.raw_os_error(),
            Some(code) if code == ERROR_PIPE_CONNECTED as i32 || code == ERROR_NO_DATA as i32
        ) {
            self.connected.store(true, Ordering::Release);
            return Ok(());
        }
        Err(error)
    }
}

pub fn take_inherited_descriptors(
    arguments: &mut Vec<OsString>,
) -> io::Result<BTreeMap<u32, File>> {
    let Some(mapping) = arguments
        .first()
        .and_then(|argument| argument.to_str()?.strip_prefix(DESCRIPTORS_PREFIX))
    else {
        return Ok(BTreeMap::new());
    };
    let standard = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .map(|id| unsafe { GetStdHandle(id) });
    let mut handles = BTreeSet::new();
    let mut descriptors = BTreeMap::new();
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid inherited descriptor");
    for entry in mapping.split(',').filter(|entry| !entry.is_empty()) {
        let (fd, handle) = entry.split_once(':').ok_or_else(invalid)?;
        let fd = fd.parse::<u32>().map_err(|_| invalid())?;
        let value = handle.parse::<usize>().map_err(|_| invalid())?;
        let handle = value as HANDLE;
        let mut flags = 0;
        if fd < 3
            || descriptors.contains_key(&fd)
            || standard.contains(&handle)
            || !handles.insert(value)
            || unsafe { GetHandleInformation(handle, &mut flags) } == 0
            || flags != HANDLE_FLAG_INHERIT
            || unsafe { GetFileType(handle) } == FILE_TYPE_UNKNOWN
        {
            return Err(invalid());
        }
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        descriptors.insert(fd, File::from(owned(handle)?));
    }
    arguments.remove(0);
    Ok(descriptors)
}

pub fn standard_input() -> io::Result<File> {
    Ok(File::from(duplicate_stream(None, STD_INPUT_HANDLE)?))
}

pub fn spawn_console(executable: &Path, arguments: &[OsString]) -> io::Result<()> {
    let application: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
    let mut line = command_line(executable.as_os_str(), arguments)?;
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..STARTUPINFOW::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    if unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NEW_CONSOLE,
            null(),
            null(),
            &startup,
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        drop(OwnedHandle::from_raw_handle(info.hProcess));
        drop(OwnedHandle::from_raw_handle(info.hThread));
    }
    Ok(())
}

pub fn has_console() -> bool {
    unsafe { GetConsoleCP() != 0 }
}

pub fn attach_interrupt() -> io::Result<()> {
    if has_console() && INTERRUPT.get().is_none() {
        let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        let _ = INTERRUPT.set(event);
        if unsafe { SetConsoleCtrlHandler(Some(on_control_event), 1) } == 0
            || unsafe { SetConsoleCtrlHandler(None, 0) } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn ignore_console_interrupts() {
    IGNORE_CONSOLE_INTERRUPTS.store(true, Ordering::Release);
}

fn console_signal_for_event(event: u32) -> Option<i32> {
    match event {
        CTRL_C_EVENT => Some(2),
        CTRL_BREAK_EVENT => Some(3),
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => Some(1),
        _ => None,
    }
}

unsafe extern "system" fn on_control_event(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT)
        && IGNORE_CONSOLE_INTERRUPTS.load(Ordering::Acquire)
    {
        return 1;
    }
    if let Some(signal) = console_signal_for_event(event)
        && let Some(interrupt) = INTERRUPT.get()
    {
        CONSOLE_SIGNAL.store(signal as u64, Ordering::Release);
        unsafe { SetEvent(interrupt.as_raw_handle()) };
        return 1;
    }
    0
}

pub fn wait_console_input(input: HANDLE) -> io::Result<bool> {
    let interrupt = INTERRUPT
        .get()
        .ok_or_else(|| io::Error::other("interrupt handler not initialized"))?;
    let handles = [interrupt.as_raw_handle(), input];
    loop {
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 100) } {
            WAIT_OBJECT_0 => return Ok(false),
            result if result == WAIT_OBJECT_0 + 1 => return Ok(true),
            WAIT_TIMEOUT if signals_pending() || child_completion_pending() => {
                return Ok(false);
            }
            WAIT_TIMEOUT => {}
            _ => return Err(io::Error::last_os_error()),
        }
    }
}

pub fn interrupted() -> bool {
    INTERRUPT.get().is_some_and(|interrupt| unsafe {
        WaitForSingleObject(interrupt.as_raw_handle(), 0) == WAIT_OBJECT_0
    })
}

pub fn clear_interrupt() {
    if let Some(interrupt) = INTERRUPT.get() {
        unsafe { ResetEvent(interrupt.as_raw_handle()) };
    }
    CONSOLE_SIGNAL.store(2, Ordering::Release);
}

pub fn console_signal() -> i32 {
    CONSOLE_SIGNAL.load(Ordering::Acquire) as i32
}

pub struct Group {
    handle: OwnedHandle,
    managed: Cell<bool>,
    inherited_processes: RefCell<Vec<OwnedHandle>>,
}
pub struct Process(OwnedHandle);
#[derive(Clone, Copy, Default)]
pub struct CpuTimes {
    pub user: u64,
    pub system: u64,
}

fn filetime_ticks(time: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

pub fn current_process_times() -> io::Result<CpuTimes> {
    let mut created = windows_sys::Win32::Foundation::FILETIME::default();
    let mut exited = windows_sys::Win32::Foundation::FILETIME::default();
    let mut kernel = windows_sys::Win32::Foundation::FILETIME::default();
    let mut user = windows_sys::Win32::Foundation::FILETIME::default();
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(CpuTimes {
        user: filetime_ticks(user),
        system: filetime_ticks(kernel),
    })
}

impl Group {
    pub fn new() -> io::Result<Self> {
        Self::create(true)
    }

    pub fn new_inherited() -> io::Result<Self> {
        Self::create(false)
    }

    fn create(managed: bool) -> io::Result<Self> {
        let group = Self {
            handle: owned(unsafe { CreateJobObjectW(null(), null()) })?,
            managed: Cell::new(managed),
            inherited_processes: RefCell::new(Vec::new()),
        };
        group.kill_on_close(true)?;
        Ok(group)
    }

    pub fn allow_remaining_processes(&self) -> io::Result<()> {
        self.kill_on_close(false)
    }

    pub fn cpu_times(&self) -> io::Result<CpuTimes> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        if unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(CpuTimes {
            user: u64::try_from(info.TotalUserTime).unwrap_or_default(),
            system: u64::try_from(info.TotalKernelTime).unwrap_or_default(),
        })
    }

    #[cfg(not(test))]
    pub(crate) fn process_ids(&self) -> io::Result<Vec<u32>> {
        if !self.managed.get() {
            return self.inherited_process_ids();
        }
        let mut ids = crate::children::suspension::process_ids(self)?
            .into_iter()
            .collect::<BTreeSet<_>>();
        add_descendant_process_ids(&mut ids)?;
        Ok(ids.into_iter().collect())
    }

    #[cfg(test)]
    pub(crate) fn process_ids(&self) -> io::Result<Vec<u32>> {
        Ok(Vec::new())
    }

    #[cfg(not(test))]
    fn inherited_process_ids(&self) -> io::Result<Vec<u32>> {
        let mut ids = BTreeSet::new();
        for process in self.inherited_processes.borrow().iter() {
            if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                continue;
            }
            let pid = unsafe {
                windows_sys::Win32::System::Threading::GetProcessId(process.as_raw_handle())
            };
            if pid != 0 {
                ids.insert(pid);
            }
        }
        add_descendant_process_ids(&mut ids)?;
        Ok(ids.into_iter().collect())
    }

    #[cfg(not(test))]
    pub(crate) fn is_ancestor_of_any(
        &self,
        ancestor: u32,
        descendants: &[u32],
    ) -> io::Result<bool> {
        let parents = process_tree()?
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>();
        for descendant in descendants {
            let mut current = *descendant;
            let mut seen = BTreeSet::new();
            while let Some(parent) = parents.get(&current).copied() {
                if !seen.insert(current) {
                    break;
                }
                if parent == ancestor {
                    return Ok(true);
                }
                current = parent;
            }
        }
        Ok(false)
    }

    #[cfg(test)]
    pub(crate) fn is_ancestor_of_any(
        &self,
        _ancestor: u32,
        _descendants: &[u32],
    ) -> io::Result<bool> {
        Ok(false)
    }

    fn kill_on_close(&self, enabled: bool) -> io::Result<()> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        if enabled {
            info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        if unsafe {
            SetInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&info) as u32,
            )
        } == 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn spawn(
        &self,
        executable: &Path,
        arguments: &[OsString],
        streams: [Option<&File>; 3],
    ) -> io::Result<Process> {
        self.spawn_shell(executable, arguments, streams, &[])
    }

    pub fn spawn_shell(
        &self,
        executable: &Path,
        arguments: &[OsString],
        streams: [Option<&File>; 3],
        descriptors: &[(u32, &File)],
    ) -> io::Result<Process> {
        self.spawn_shell_with_descriptors(executable, arguments, streams, descriptors)
    }

    fn spawn_shell_with_descriptors(
        &self,
        executable: &Path,
        arguments: &[OsString],
        streams: [Option<&File>; 3],
        descriptors: &[(u32, &File)],
    ) -> io::Result<Process> {
        let handles = [
            duplicate_stream(streams[0], STD_INPUT_HANDLE)?,
            duplicate_stream(streams[1], STD_OUTPUT_HANDLE)?,
            duplicate_stream(streams[2], STD_ERROR_HANDLE)?,
        ];
        let raw = handles.each_ref().map(AsRawHandle::as_raw_handle);
        let mut inherited = raw.to_vec();
        let mut extra_handles = Vec::with_capacity(descriptors.len());
        let mut mapping = DESCRIPTORS_PREFIX.to_owned();
        for (index, (fd, file)) in descriptors.iter().enumerate() {
            let handle = duplicate_inheritable(file.as_raw_handle())?;
            let value = handle.as_raw_handle();
            if index != 0 {
                mapping.push(',');
            }
            write!(mapping, "{fd}:{}", value as usize).unwrap();
            inherited.push(value);
            extra_handles.push(handle);
        }
        let mut attributes = Attributes::new()?;
        attributes.inherit(&inherited)?;

        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        [
            startup.StartupInfo.hStdInput,
            startup.StartupInfo.hStdOutput,
            startup.StartupInfo.hStdError,
        ] = raw;
        startup.lpAttributeList = attributes.raw();

        let application: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
        let mut line = if descriptors.is_empty() {
            command_line(executable.as_os_str(), arguments)?
        } else {
            let operands = std::iter::once(OsString::from(mapping))
                .chain(arguments.iter().cloned())
                .collect::<Vec<_>>();
            command_line(executable.as_os_str(), &operands)?
        };
        let mut info = PROCESS_INFORMATION::default();
        let normal_flags =
            CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP | EXTENDED_STARTUPINFO_PRESENT;
        let mut inherited_job = !self.managed.get();
        if unsafe {
            CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                normal_flags,
                null(),
                null(),
                &startup.StartupInfo,
                &mut info,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            return Err(error);
        }
        let process = Process(unsafe { OwnedHandle::from_raw_handle(info.hProcess) });
        let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
        if !inherited_job
            && unsafe {
                AssignProcessToJobObject(self.handle.as_raw_handle(), process.0.as_raw_handle())
            } == 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                self.managed.set(false);
                inherited_job = true;
            } else {
                unsafe {
                    TerminateProcess(process.0.as_raw_handle(), 126);
                    WaitForSingleObject(process.0.as_raw_handle(), INFINITE);
                }
                return Err(error);
            }
        }
        let tracked = if inherited_job {
            match duplicate_handle(process.0.as_raw_handle()) {
                Ok(handle) => Some(handle),
                Err(error) => {
                    unsafe {
                        TerminateProcess(process.0.as_raw_handle(), 126);
                        WaitForSingleObject(process.0.as_raw_handle(), INFINITE);
                    }
                    return Err(error);
                }
            }
        } else {
            None
        };
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            let error = io::Error::last_os_error();
            unsafe {
                TerminateProcess(process.0.as_raw_handle(), 126);
                WaitForSingleObject(process.0.as_raw_handle(), INFINITE);
            }
            return Err(error);
        }
        if let Some(tracked) = tracked {
            self.inherited_processes.borrow_mut().push(tracked);
        }
        Ok(process)
    }

    pub fn interrupt(&self) -> io::Result<()> {
        self.terminate(130)
    }

    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        if !self.managed.get() {
            let mut processes = self.inherited_processes.borrow_mut();
            let mut error = None;
            for process in processes.iter() {
                if unsafe { TerminateProcess(process.as_raw_handle(), exit_code) } == 0
                    && error.is_none()
                {
                    error = Some(io::Error::last_os_error());
                }
            }
            for process in processes.iter() {
                unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
            }
            processes.clear();
            return error.map_or(Ok(()), Err);
        }
        let job = self.handle.as_raw_handle();
        if unsafe { TerminateJobObject(job, exit_code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.wait_for_empty()
    }

    pub(crate) fn terminate_member(&self, pid: u32, exit_code: u32) -> io::Result<bool> {
        if self.managed.get() {
            return Ok(false);
        }
        for process in self.inherited_processes.borrow().iter() {
            let process_id = unsafe {
                windows_sys::Win32::System::Threading::GetProcessId(process.as_raw_handle())
            };
            if process_id != pid {
                continue;
            }
            if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                return Ok(true);
            }
            if unsafe { TerminateProcess(process.as_raw_handle(), exit_code) } == 0 {
                let error = io::Error::last_os_error();
                if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                    return Ok(true);
                }
                return Err(error);
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub fn wait_for_empty(&self) -> io::Result<()> {
        if !self.managed.get() {
            let mut processes = self.inherited_processes.borrow_mut();
            for process in processes.iter() {
                if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
            }
            processes.clear();
            return Ok(());
        }
        loop {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            if unsafe {
                QueryInformationJobObject(
                    self.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of_val(&info) as u32,
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if info.ActiveProcesses == 0 {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl AsRawHandle for Group {
    fn as_raw_handle(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }
}

impl Process {
    pub fn notify_on_exit(&self) -> io::Result<()> {
        let process = self.0.try_clone()?;
        std::thread::Builder::new()
            .name("wbash-child-watcher".to_owned())
            .spawn(move || {
                unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
                notify_child_completion();
            })?;
        Ok(())
    }

    pub fn wait(&mut self) -> io::Result<Option<i32>> {
        let process = self.0.as_raw_handle();
        let result = if let Some(interrupt) = INTERRUPT.get() {
            let handles = [interrupt.as_raw_handle(), process];
            match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) } {
                WAIT_OBJECT_0 => return Ok(None),
                result => result - 1,
            }
        } else {
            unsafe { WaitForSingleObject(process, INFINITE) }
        };
        if result != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut exit = 0;
        if unsafe { GetExitCodeProcess(process, &mut exit) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(exit as i32))
    }

    pub fn try_wait(&mut self) -> io::Result<Option<i32>> {
        let process = self.0.as_raw_handle();
        match unsafe { WaitForSingleObject(process, 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut exit = 0;
                if unsafe { GetExitCodeProcess(process, &mut exit) } == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(Some(exit as i32))
                }
            }
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn id(&self) -> u32 {
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.0.as_raw_handle()) }
    }
}

pub fn terminate_process(pid: u32, exit_code: u32) -> io::Result<()> {
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if unsafe { TerminateProcess(handle.as_raw_handle(), exit_code) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn process_exists(pid: u32) -> bool {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    (unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) }) == WAIT_TIMEOUT
}

fn duplicate_stream(file: Option<&File>, standard: u32) -> io::Result<OwnedHandle> {
    let source = file.map_or_else(
        || unsafe { GetStdHandle(standard) },
        AsRawHandle::as_raw_handle,
    );
    let fallback;
    let source = if source.is_null() || source == INVALID_HANDLE_VALUE {
        fallback = File::options()
            .read(standard == STD_INPUT_HANDLE)
            .write(standard != STD_INPUT_HANDLE)
            .open("NUL")?;
        fallback.as_raw_handle()
    } else {
        source
    };
    duplicate_inheritable(source)
}

fn duplicate_inheritable(source: HANDLE) -> io::Result<OwnedHandle> {
    let process = unsafe { GetCurrentProcess() };
    let mut duplicate = null_mut();
    if unsafe {
        DuplicateHandle(
            process,
            source,
            process,
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        owned(duplicate)
    }
}

fn duplicate_handle(source: HANDLE) -> io::Result<OwnedHandle> {
    let process = unsafe { GetCurrentProcess() };
    let mut duplicate = null_mut();
    if unsafe {
        DuplicateHandle(
            process,
            source,
            process,
            &mut duplicate,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        owned(duplicate)
    }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(storage))
    }

    fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    fn inherit(&mut self, handles: &[HANDLE]) -> io::Result<()> {
        if unsafe {
            UpdateProcThreadAttribute(
                self.raw(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.raw()) };
    }
}

fn command_line(executable: &OsStr, arguments: &[OsString]) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const SPACE: u16 = b' ' as u16;
    const BACKSLASH: u16 = b'\\' as u16;

    let mut command = vec![QUOTE];
    command.extend(executable.encode_wide());
    command.push(QUOTE);
    for argument in arguments {
        command.push(SPACE);
        if !argument.is_empty()
            && !argument.encode_wide().any(|unit| {
                b" \t\r\n\"&|<>^()"
                    .iter()
                    .any(|&byte| unit == u16::from(byte))
            })
        {
            command.extend(argument.encode_wide());
            continue;
        }
        command.push(QUOTE);
        let mut slashes = 0;
        for unit in argument.encode_wide() {
            if unit == BACKSLASH {
                slashes += 1;
                continue;
            }
            command.extend(std::iter::repeat_n(BACKSLASH, slashes));
            if unit == QUOTE {
                command.extend(std::iter::repeat_n(BACKSLASH, slashes + 1));
            }
            command.push(unit);
            slashes = 0;
        }
        command.extend(std::iter::repeat_n(BACKSLASH, slashes * 2));
        command.push(QUOTE);
    }
    if command.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "command line contains a null character",
        ));
    }
    command.push(0);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, console_signal_for_event,
        decode_console_unit,
    };
    use windows_sys::Win32::System::Console::{CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT};

    #[test]
    fn maps_windows_console_events_to_bash_signals() {
        assert_eq!(console_signal_for_event(CTRL_C_EVENT), Some(2));
        assert_eq!(console_signal_for_event(CTRL_BREAK_EVENT), Some(3));
        assert_eq!(console_signal_for_event(CTRL_CLOSE_EVENT), Some(1));
        assert_eq!(console_signal_for_event(CTRL_LOGOFF_EVENT), Some(1));
        assert_eq!(console_signal_for_event(CTRL_SHUTDOWN_EVENT), Some(1));
        assert_eq!(console_signal_for_event(99), None);
    }

    #[test]
    fn decodes_console_surrogate_pairs_and_invalid_units() {
        let mut pending = None;
        assert_eq!(decode_console_unit(0xd83d, &mut pending), [None, None]);
        assert_eq!(
            decode_console_unit(0xde00, &mut pending),
            [Some('😀'), None]
        );
        assert_eq!(
            decode_console_unit(0xde00, &mut pending),
            [Some('\u{fffd}'), None]
        );
        assert_eq!(decode_console_unit(0xd800, &mut pending), [None, None]);
        assert_eq!(
            decode_console_unit(u16::from(b'A'), &mut pending),
            [Some('\u{fffd}'), Some('A')]
        );
        assert_eq!(pending, None);
    }
}
