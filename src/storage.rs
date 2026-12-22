use crate::files::windows_path;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub fn du(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (summary, human, operands) = match parse_du(arguments) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "du: {message}");
            return 2;
        }
    };
    let operands = if operands.is_empty() {
        vec![OsString::from(".")]
    } else {
        operands
    };
    let mut status = 0;
    for operand in operands {
        let path = windows_path(&operand);
        let mut rows = Vec::new();
        match collect_sizes(&path, &path, summary, true, &mut rows) {
            Ok(_) => {
                for (size, name) in rows {
                    if let Err(error) = writeln!(output, "{}\t{}", format_size(size, human), name) {
                        return output_failure("du", error, errors, status);
                    }
                }
            }
            Err(error) => {
                let _ = writeln!(errors, "du: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
    status
}

fn parse_du(arguments: &[OsString]) -> Result<(bool, bool, Vec<OsString>), String> {
    let mut summary = false;
    let mut human = false;
    let mut operands = Vec::new();
    let mut options = true;
    for argument in arguments {
        if options && argument == "--" {
            options = false;
            continue;
        }
        if options && argument.as_encoded_bytes().starts_with(b"-") {
            match argument.to_str() {
                Some(option) if option.len() > 1 => {
                    for flag in option[1..].bytes() {
                        match flag {
                            b's' => summary = true,
                            b'h' => human = true,
                            _ => {
                                return Err(format!("unsupported option -{}", char::from(flag)));
                            }
                        }
                    }
                }
                Some(_) | None => return Err("unsupported option".into()),
            }
        } else {
            operands.push(argument.clone());
        }
    }
    Ok((summary, human, operands))
}

fn collect_sizes(
    path: &Path,
    display_path: &Path,
    summary: bool,
    root: bool,
    rows: &mut Vec<(u64, String)>,
) -> std::io::Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    let mut total = allocated_size(path)?;
    if metadata.is_dir() && !is_reparse_point(&metadata) {
        for item in fs::read_dir(path)? {
            let item = item?;
            let item_path = item.path();
            let item_meta = fs::symlink_metadata(&item_path)?;
            if item_meta.is_dir() && !is_reparse_point(&item_meta) {
                total = total.saturating_add(collect_sizes(
                    &item_path,
                    &display_path.join(item.file_name()),
                    summary,
                    false,
                    rows,
                )?);
            } else {
                total = total.saturating_add(allocated_size(&item_path)?);
            }
        }
    }
    if root || !summary {
        rows.push((total, display_path.to_string_lossy().into_owned()));
    }
    Ok(total)
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn allocated_size(path: &Path) -> std::io::Result<u64> {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    #[repr(C)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            creation: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0x80,
            0x1 | 0x2 | 0x4,
            std::ptr::null_mut(),
            3,
            0x02000000 | 0x00200000,
            std::ptr::null_mut(),
        )
    };
    if raw as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { std::fs::File::from_raw_handle(raw) };
    let mut info = std::mem::MaybeUninit::<FileStandardInfo>::uninit();
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            1,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FileStandardInfo>() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(info.allocation_size.max(0) as u64)
}

#[cfg(not(windows))]
fn allocated_size(path: &Path) -> std::io::Result<u64> {
    Ok(fs::symlink_metadata(path)?.len())
}

pub fn df(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let (human, operands) = match parse_df(arguments) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "df: {message}");
            return 2;
        }
    };
    let operands = if operands.is_empty() {
        vec![
            std::env::current_dir()
                .map(|path| path.into_os_string())
                .unwrap_or_else(|_| OsString::from(".")),
        ]
    } else {
        operands
    };
    if let Err(error) = writeln!(output, "Filesystem\tSize\tUsed\tAvail\tUse%\tMounted on") {
        return output_failure("df", error, errors, 0);
    }
    let mut status = 0;
    for operand in operands {
        let path = windows_path(&operand);
        match volume_space(&path) {
            Ok((total, used, available, volume)) => {
                let percent = (u128::from(used) * 100 + u128::from(total.saturating_sub(1)))
                    .checked_div(u128::from(total))
                    .unwrap_or(0);
                if let Err(error) = writeln!(
                    output,
                    "{}\t{}\t{}\t{}\t{}%\t{}",
                    volume.display(),
                    format_size(total, human),
                    format_size(used, human),
                    format_size(available, human),
                    percent,
                    volume.display()
                ) {
                    return output_failure("df", error, errors, status);
                }
            }
            Err(error) => {
                let _ = writeln!(errors, "df: {}: {error}", operand.to_string_lossy());
                status = 1;
            }
        }
    }
    status
}

fn output_failure(
    command: &str,
    error: std::io::Error,
    errors: &mut dyn Write,
    prior_status: i32,
) -> i32 {
    if error.kind() == std::io::ErrorKind::BrokenPipe {
        prior_status
    } else {
        let _ = writeln!(errors, "{command}: write error: {error}");
        1
    }
}

fn parse_df(arguments: &[OsString]) -> Result<(bool, Vec<OsString>), String> {
    let mut human = false;
    let mut operands = Vec::new();
    let mut options = true;
    for argument in arguments {
        if options && argument == "--" {
            options = false;
        } else if options && argument.as_encoded_bytes().starts_with(b"-") {
            match argument.to_str() {
                Some("-h") => human = true,
                Some(option) => return Err(format!("unsupported option {option}")),
                None => return Err("unsupported option".into()),
            }
        } else {
            operands.push(argument.clone());
        }
    }
    Ok((human, operands))
}

#[cfg(windows)]
fn volume_space(path: &Path) -> std::io::Result<(u64, u64, u64, PathBuf)> {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumePathNameW(path: *const u16, volume: *mut u16, length: u32) -> i32;
        fn GetDiskSpaceInformationW(root_path: *const u16, info: *mut DiskSpaceInformation) -> i32;
    }
    #[repr(C)]
    struct DiskSpaceInformation {
        actual_total_allocation_units: u64,
        actual_available_allocation_units: u64,
        actual_pool_unavailable_allocation_units: u64,
        caller_total_allocation_units: u64,
        caller_available_allocation_units: u64,
        caller_pool_unavailable_allocation_units: u64,
        used_allocation_units: u64,
        total_reserved_allocation_units: u64,
        volume_storage_reserve_allocation_units: u64,
        available_committed_allocation_units: u64,
        pool_available_allocation_units: u64,
        sectors_per_allocation_unit: u32,
        bytes_per_sector: u32,
    }
    fs::metadata(path)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut volume = vec![0u16; 32768];
    if unsafe { GetVolumePathNameW(wide.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let end = volume
        .iter()
        .position(|character| *character == 0)
        .unwrap_or(volume.len());
    use std::os::windows::ffi::OsStringExt;
    let volume = PathBuf::from(OsString::from_wide(&volume[..end]));
    let volume_wide: Vec<u16> = volume.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut info = std::mem::MaybeUninit::<DiskSpaceInformation>::uninit();
    let result = unsafe { GetDiskSpaceInformationW(volume_wide.as_ptr(), info.as_mut_ptr()) };
    if result != 0 {
        return Err(if result as u32 >> 16 == 0x8007 {
            io::Error::from_raw_os_error(result & 0xffff)
        } else {
            io::Error::other(format!("GetDiskSpaceInformationW failed ({result:#x})"))
        });
    }
    let info = unsafe { info.assume_init() };
    let bytes_per_unit = u64::from(info.sectors_per_allocation_unit)
        .saturating_mul(u64::from(info.bytes_per_sector));
    Ok((
        info.actual_total_allocation_units
            .saturating_mul(bytes_per_unit),
        info.used_allocation_units.saturating_mul(bytes_per_unit),
        info.caller_available_allocation_units
            .saturating_mul(bytes_per_unit),
        volume,
    ))
}

#[cfg(not(windows))]
fn volume_space(path: &Path) -> std::io::Result<(u64, u64, u64, PathBuf)> {
    if !path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "path not found",
        ));
    }
    Ok((0, 0, 0, path.to_path_buf()))
}

fn format_size(size: u64, human: bool) -> String {
    if !human || size < 1024 {
        return size.to_string();
    }
    let units = ["K", "M", "G", "T", "P", "E"];
    let mut value = size as f64;
    for unit in units {
        value /= 1024.0;
        if value < 10.0 {
            return format!("{value:.1}{unit}");
        }
        if value < 1024.0 {
            return format!("{value:.0}{unit}");
        }
    }
    format!("{value:.0}E")
}
