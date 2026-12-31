use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE, LocalFree, SYSTEMTIME};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    GROUP_SECURITY_INFORMATION, GetSidSubAuthority, GetSidSubAuthorityCount, LookupAccountSidW,
    OWNER_SECURITY_INFORMATION, PSID,
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};

pub const EPOCH: i128 = 116_444_736_000_000_000;
pub const TICKS_PER_SECOND: i128 = 10_000_000;

#[derive(Default)]
pub struct Account {
    pub id: Option<u32>,
    pub name: Option<String>,
}

#[derive(Default)]
pub struct FileInfo {
    pub size: u64,
    pub allocated: u64,
    pub inode: u128,
    pub device: u64,
    pub links: u32,
    pub mode: u32,
    pub access: i64,
    pub modify: i64,
    pub change: i64,
    pub birth: i64,
    pub link: Option<PathBuf>,
}

pub struct Volume {
    pub root: PathBuf,
    pub block_size: u64,
}

pub struct VolumeInfo {
    pub name: String,
    pub serial: u32,
    pub name_limit: u32,
    pub total: u64,
    pub free: u64,
    pub available: u64,
}

pub fn open(path: &Path, follow: bool) -> io::Result<File> {
    let flags = FILE_FLAG_BACKUP_SEMANTICS
        | if follow {
            0
        } else {
            FILE_FLAG_OPEN_REPARSE_POINT
        };
    let mut options = OpenOptions::new();
    options.custom_flags(flags);
    options
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .open(path)
        .or_else(|error| {
            if error.kind() != io::ErrorKind::PermissionDenied {
                return Err(error);
            }
            options.access_mode(FILE_READ_ATTRIBUTES).open(path)
        })
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn replace_readonly(temporary: &Path, destination: &Path) -> io::Result<()> {
    let source = OpenOptions::new().access_mode(DELETE).open(temporary)?;
    let temporary = std::fs::canonicalize(temporary)?;
    let temporary = crate::windows_permissions::wide(temporary.as_os_str())?;
    unsafe {
        check(SetFileAttributesW(
            temporary.as_ptr(),
            FILE_ATTRIBUTE_NORMAL,
        ))?
    };
    rename_open_file(&source, destination, true)
}

pub(crate) fn rename_open_file(source: &File, destination: &Path, replace: bool) -> io::Result<()> {
    const REPLACE_IF_EXISTS: u32 = 0x01;
    const IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;
    let destination = std::path::absolute(destination)?;
    let destination = crate::windows_permissions::wide(destination.as_os_str())?;
    let offset = offset_of!(FILE_RENAME_INFO, FileName);
    let length = size_of::<FILE_RENAME_INFO>().max(offset + size_of_val(destination.as_slice()));
    let mut buffer = vec![0_usize; length.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    unsafe {
        (*info).Anonymous.ReplaceIfExists = replace;
        (*info).FileNameLength = ((destination.len() - 1) * size_of::<u16>()) as u32;
        buffer
            .as_mut_ptr()
            .cast::<u8>()
            .add(offset)
            .cast::<u16>()
            .copy_from_nonoverlapping(destination.as_ptr(), destination.len());
        let result = check(SetFileInformationByHandle(
            source.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            length as u32,
        ));
        if !replace
            || !result
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
        {
            return result;
        }
        (*info).Anonymous.Flags = REPLACE_IF_EXISTS | IGNORE_READONLY_ATTRIBUTE;
        check(SetFileInformationByHandle(
            source.as_raw_handle(),
            FileRenameInfoEx,
            info.cast(),
            length as u32,
        ))
    }
}

impl FileInfo {
    pub fn read(handle: HANDLE, path: &Path, follow: bool) -> io::Result<Self> {
        match unsafe { GetFileType(handle) } {
            FILE_TYPE_CHAR => {
                return Ok(Self {
                    mode: 0o20666,
                    links: 1,
                    ..Self::default()
                });
            }
            FILE_TYPE_PIPE => {
                return Ok(Self {
                    mode: 0o10600,
                    links: 1,
                    ..Self::default()
                });
            }
            FILE_TYPE_DISK => {}
            _ => return Err(io::Error::last_os_error()),
        }
        let mut basic = FILE_BASIC_INFO::default();
        let mut standard = FILE_STANDARD_INFO::default();
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        let mut identity = FILE_ID_INFO::default();
        let mut legacy = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            check(GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of_val(&basic) as u32,
            ))?;
            check(GetFileInformationByHandleEx(
                handle,
                FileStandardInfo,
                (&mut standard as *mut FILE_STANDARD_INFO).cast(),
                size_of_val(&standard) as u32,
            ))?;
            if GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                (&mut identity as *mut FILE_ID_INFO).cast(),
                size_of_val(&identity) as u32,
            ) == 0
            {
                check(GetFileInformationByHandle(handle, &mut legacy))?;
            }
            if !follow && basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                check(GetFileInformationByHandleEx(
                    handle,
                    FileAttributeTagInfo,
                    (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                    size_of_val(&tag) as u32,
                ))?;
            }
        }
        let link = if matches!(
            tag.ReparseTag,
            IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT
        ) {
            Some(std::fs::read_link(path)?)
        } else {
            None
        };
        let mut inode = u128::from_le_bytes(identity.FileId.Identifier);
        if inode == 0 {
            inode = (u128::from(legacy.nFileIndexHigh) << 32) | u128::from(legacy.nFileIndexLow);
        }
        let writable = basic.FileAttributes & FILE_ATTRIBUTE_READONLY == 0;
        let mode = if link.is_some() {
            0o120777
        } else if standard.Directory {
            if writable { 0o40755 } else { 0o40555 }
        } else if writable {
            0o100644
        } else {
            0o100444
        };
        Ok(Self {
            size: link
                .as_ref()
                .map_or(standard.EndOfFile.max(0) as u64, |target| {
                    target.as_os_str().as_encoded_bytes().len() as u64
                }),
            allocated: standard.AllocationSize.max(0) as u64,
            inode,
            device: identity.VolumeSerialNumber | u64::from(legacy.dwVolumeSerialNumber),
            links: standard.NumberOfLinks,
            mode,
            access: basic.LastAccessTime,
            modify: basic.LastWriteTime,
            change: basic.ChangeTime,
            birth: basic.CreationTime,
            link,
        })
    }
}

pub fn accounts(handle: HANDLE) -> (Account, Account) {
    let mut owner = null_mut();
    let mut group = null_mut();
    let mut descriptor = null_mut();
    if unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
            &mut owner,
            &mut group,
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    } != 0
    {
        return (Account::default(), Account::default());
    }
    let result = (account(owner), account(group));
    unsafe { LocalFree(descriptor) };
    result
}

pub(crate) fn account(sid: PSID) -> Account {
    if sid.is_null() {
        return Account::default();
    }
    let count = unsafe { *GetSidSubAuthorityCount(sid) };
    let id = (count != 0).then(|| unsafe { *GetSidSubAuthority(sid, u32::from(count - 1)) });
    let mut length = 0;
    let mut domain_length = 0;
    let mut kind = 0;
    unsafe {
        LookupAccountSidW(
            null(),
            sid,
            null_mut(),
            &mut length,
            null_mut(),
            &mut domain_length,
            &mut kind,
        );
    }
    let mut name = vec![0; length as usize];
    let mut domain = vec![0; domain_length as usize];
    let name = (length > 0
        && unsafe {
            LookupAccountSidW(
                null(),
                sid,
                name.as_mut_ptr(),
                &mut length,
                domain.as_mut_ptr(),
                &mut domain_length,
                &mut kind,
            )
        } != 0)
        .then(|| String::from_utf16_lossy(&name[..length as usize]));
    Account { id, name }
}

impl Volume {
    pub fn read(handle: HANDLE) -> io::Result<Self> {
        let mut path = vec![0; 32768];
        let length = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                path.as_mut_ptr(),
                path.len() as u32,
                FILE_NAME_OPENED,
            )
        };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length as usize >= path.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path is too long",
            ));
        }
        let mut wide_root = vec![0; 32768];
        unsafe {
            check(GetVolumePathNameW(
                path.as_ptr(),
                wide_root.as_mut_ptr(),
                wide_root.len() as u32,
            ))?;
        }
        let mut sectors = 0;
        let mut bytes = 0;
        let mut free = 0;
        let mut total = 0;
        unsafe {
            check(GetDiskFreeSpaceW(
                wide_root.as_ptr(),
                &mut sectors,
                &mut bytes,
                &mut free,
                &mut total,
            ))?;
        }
        let end = wide_root
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(wide_root.len());
        let root = PathBuf::from(OsString::from_wide(&wide_root[..end]));
        Ok(Self {
            root,
            block_size: u64::from(sectors) * u64::from(bytes),
        })
    }

    pub fn info(&self, file: &File) -> io::Result<VolumeInfo> {
        let mut name = [0; 256];
        let mut serial = 0;
        let mut name_limit = 0;
        let mut total = 0;
        let mut free = 0;
        let mut available = 0;
        let root: Vec<_> = self.root.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            check(GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                null_mut(),
                0,
                &mut serial,
                &mut name_limit,
                null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            ))?;
            check(GetDiskFreeSpaceExW(
                root.as_ptr(),
                &mut available,
                &mut total,
                &mut free,
            ))?;
        }
        let end = name
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(name.len());
        Ok(VolumeInfo {
            name: String::from_utf16_lossy(&name[..end]),
            serial,
            name_limit,
            total: total / self.block_size,
            free: free / self.block_size,
            available: available / self.block_size,
        })
    }
}

pub fn timestamp(ticks: i64) -> String {
    if ticks <= 0 {
        return "-".into();
    }
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    if unsafe { FileTimeToSystemTime(&file_time, &mut utc) } == 0 {
        return "-".into();
    }
    let mut local = utc;
    let mut offset_minutes = 0;
    if !matches!(
        std::env::var("TZ").as_deref(),
        Ok("UTC" | "UTC0" | "GMT" | "GMT0" | "Etc/UTC" | "")
    ) {
        let mut local_time = FILETIME::default();
        if unsafe { SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) } != 0
            && unsafe { SystemTimeToFileTime(&local, &mut local_time) } != 0
        {
            let local_ticks =
                (i64::from(local_time.dwHighDateTime) << 32) | i64::from(local_time.dwLowDateTime);
            offset_minutes = (local_ticks - (ticks - ticks % 10_000)) / 600_000_000;
        } else {
            local = utc;
        }
    }
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let offset_minutes = offset_minutes.unsigned_abs();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:09} {sign}{:02}{:02}",
        local.wYear,
        local.wMonth,
        local.wDay,
        local.wHour,
        local.wMinute,
        local.wSecond,
        ticks % TICKS_PER_SECOND as i64 * 100,
        offset_minutes / 60,
        offset_minutes % 60,
    )
}
