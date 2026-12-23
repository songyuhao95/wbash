use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, GetConsoleCP, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, CreateEventW, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcess, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ResetEvent, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, SetEvent, TerminateProcess,
    UpdateProcThreadAttribute, WaitForMultipleObjects, WaitForSingleObject,
};

static INTERRUPT: OnceLock<OwnedHandle> = OnceLock::new();
static IGNORE_CONSOLE_INTERRUPTS: AtomicBool = AtomicBool::new(false);
const DESCRIPTORS_PREFIX: &str = "--wbash-inherited-descriptors=";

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

unsafe extern "system" fn on_control_event(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT)
        && IGNORE_CONSOLE_INTERRUPTS.load(Ordering::Acquire)
    {
        return 1;
    }
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT)
        && let Some(interrupt) = INTERRUPT.get()
    {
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
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) } {
        WAIT_OBJECT_0 => Ok(false),
        result if result == WAIT_OBJECT_0 + 1 => Ok(true),
        _ => Err(io::Error::last_os_error()),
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
}

pub struct Group(OwnedHandle);
pub struct Process(OwnedHandle);

impl Group {
    pub fn new() -> io::Result<Self> {
        let group = Self(owned(unsafe { CreateJobObjectW(null(), null()) })?);
        group.kill_on_close(true)?;
        Ok(group)
    }

    pub fn allow_remaining_processes(&self) -> io::Result<()> {
        self.kill_on_close(false)
    }

    fn kill_on_close(&self, enabled: bool) -> io::Result<()> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        if enabled {
            info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        if unsafe {
            SetInformationJobObject(
                self.0.as_raw_handle(),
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
        let flags = CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP | EXTENDED_STARTUPINFO_PRESENT;
        if unsafe {
            CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                null(),
                null(),
                &startup.StartupInfo,
                &mut info,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let process = Process(unsafe { OwnedHandle::from_raw_handle(info.hProcess) });
        let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process.0.as_raw_handle()) }
            == 0
            || unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX
        {
            let error = io::Error::last_os_error();
            unsafe {
                TerminateProcess(process.0.as_raw_handle(), 126);
                WaitForSingleObject(process.0.as_raw_handle(), INFINITE);
            }
            return Err(error);
        }
        Ok(process)
    }

    pub fn interrupt(&self) -> io::Result<()> {
        self.terminate(130)
    }

    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        let job = self.0.as_raw_handle();
        if unsafe { TerminateJobObject(job, exit_code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.wait_for_empty()
    }

    pub fn wait_for_empty(&self) -> io::Result<()> {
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
        self.0.as_raw_handle()
    }
}

impl Process {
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
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    drop(unsafe { OwnedHandle::from_raw_handle(handle) });
    true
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
