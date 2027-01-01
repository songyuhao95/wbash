use std::collections::BTreeSet;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::JobObjects::{
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList, QueryInformationJobObject,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

use super::Group;

type ProcessOperation = unsafe extern "system" fn(HANDLE) -> i32;

static OPERATIONS: OnceLock<Option<(ProcessOperation, ProcessOperation)>> = OnceLock::new();

fn operations() -> io::Result<(ProcessOperation, ProcessOperation)> {
    OPERATIONS
        .get_or_init(|| {
            let name: Vec<_> = "ntdll.dll".encode_utf16().chain([0]).collect();
            let module = unsafe { GetModuleHandleW(name.as_ptr()) };
            if module.is_null() {
                return None;
            }
            let suspend = unsafe { GetProcAddress(module, c"NtSuspendProcess".as_ptr().cast()) }?;
            let resume = unsafe { GetProcAddress(module, c"NtResumeProcess".as_ptr().cast()) }?;
            Some(unsafe {
                (
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, ProcessOperation>(
                        suspend,
                    ),
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, ProcessOperation>(
                        resume,
                    ),
                )
            })
        })
        .ok_or_else(|| io::ErrorKind::Unsupported.into())
}

pub(crate) fn set_process_suspended(pid: u32, suspended: bool) -> io::Result<()> {
    let (suspend_process, resume_process) = operations()?;
    let handle = unsafe { OpenProcess(PROCESS_SUSPEND_RESUME | PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    let operation = if suspended {
        suspend_process
    } else {
        resume_process
    };
    let status = unsafe { operation(handle.as_raw_handle()) };
    if status < 0 {
        Err(io::Error::other(format!(
            "cannot change process {pid} suspension (NTSTATUS {status:#x})"
        )))
    } else {
        Ok(())
    }
}

pub struct Suspension {
    processes: Vec<OwnedHandle>,
    resume_process: ProcessOperation,
}

impl Suspension {
    pub fn resume(&mut self) -> io::Result<()> {
        let mut error = None;
        self.processes.retain(|process| {
            if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                return false;
            }
            let status = unsafe { (self.resume_process)(process.as_raw_handle()) };
            if status >= 0 {
                false
            } else {
                error = Some(io::Error::other(format!(
                    "cannot resume process (NTSTATUS {status:#x})"
                )));
                true
            }
        });
        error.map_or(Ok(()), Err)
    }
}

impl Drop for Suspension {
    fn drop(&mut self) {
        let _ = self.resume();
    }
}

pub(crate) fn process_ids(group: &Group) -> io::Result<Vec<u32>> {
    let mut capacity = 16usize;
    loop {
        let bytes = offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
            + capacity * size_of::<usize>();
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let list = buffer
            .as_mut_ptr()
            .cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
        let success = unsafe {
            QueryInformationJobObject(
                group.as_raw_handle(),
                JobObjectBasicProcessIdList,
                list.cast(),
                bytes as u32,
                null_mut(),
            )
        };
        if success == 0 {
            let error = io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(code) if code == ERROR_MORE_DATA as i32 || code == ERROR_INSUFFICIENT_BUFFER as i32)
            {
                return Err(error);
            }
        } else {
            let assigned = unsafe { (*list).NumberOfAssignedProcesses } as usize;
            let count = unsafe { (*list).NumberOfProcessIdsInList } as usize;
            if assigned <= capacity && count <= capacity {
                let ids =
                    unsafe { std::slice::from_raw_parts((*list).ProcessIdList.as_ptr(), count) };
                return ids
                    .iter()
                    .map(|id| u32::try_from(*id).map_err(io::Error::other))
                    .collect();
            }
            capacity = capacity.max(assigned);
        }
        capacity = capacity
            .checked_mul(2)
            .filter(|capacity| *capacity <= 65536)
            .ok_or_else(|| io::Error::other("job contains too many processes"))?;
    }
}

pub fn suspend(group: &Group) -> io::Result<Suspension> {
    let (suspend_process, resume_process) = operations()?;
    let mut suspension = Suspension {
        processes: Vec::new(),
        resume_process,
    };
    let mut suspended = BTreeSet::new();
    for _ in 0..64 {
        let ids = process_ids(group)?;
        if ids.iter().all(|id| suspended.contains(id)) {
            return Ok(suspension);
        }
        for id in ids {
            if suspended.contains(&id) {
                continue;
            }
            let handle =
                unsafe { OpenProcess(PROCESS_SUSPEND_RESUME | PROCESS_SYNCHRONIZE, 0, id) };
            if handle.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                    continue;
                }
                return Err(error);
            }
            let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
            if unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                continue;
            }
            let status = unsafe { suspend_process(handle.as_raw_handle()) };
            if status < 0 {
                if unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                    continue;
                }
                return Err(io::Error::other(format!(
                    "cannot suspend process {id} (NTSTATUS {status:#x})"
                )));
            }
            suspended.insert(id);
            suspension.processes.push(handle);
        }
    }
    Err(io::Error::other("job process list did not stabilize"))
}
