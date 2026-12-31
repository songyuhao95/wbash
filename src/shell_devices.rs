use std::ffi::OsStr;
use std::fs::File;

pub(crate) fn descriptor(path: &OsStr) -> Option<u32> {
    match path.to_str()? {
        "/dev/stdin" => Some(0),
        "/dev/stdout" => Some(1),
        "/dev/stderr" => Some(2),
        path => path
            .strip_prefix("/dev/fd/")
            .filter(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })?
            .parse()
            .ok(),
    }
}

#[cfg(windows)]
pub(crate) fn access(file: &File) -> Option<u32> {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    type QueryObject =
        unsafe extern "system" fn(HANDLE, u32, *mut core::ffi::c_void, u32, *mut u32) -> i32;
    static QUERY: OnceLock<Option<QueryObject>> = OnceLock::new();
    let query = (*QUERY.get_or_init(|| {
        let name: Vec<_> = "ntdll.dll".encode_utf16().chain([0]).collect();
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        let address = unsafe { GetProcAddress(module, c"NtQueryObject".as_ptr().cast()) }?;
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryObject>(address)
        })
    }))?;
    let mut information = [0u32; 14];
    let mut returned = 0;
    let status = unsafe {
        query(
            file.as_raw_handle(),
            0,
            information.as_mut_ptr().cast(),
            size_of_val(&information) as u32,
            &mut returned,
        )
    };
    (status >= 0).then_some(information[1])
}
