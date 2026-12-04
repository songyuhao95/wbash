use std::ffi::{OsStr, OsString, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetSecurityInfo, SE_FILE_OBJECT, SetSecurityInfo,
};
use windows_sys::Win32::Security::{
    ACL, EqualSid, GROUP_SECURITY_INFORMATION, LookupAccountNameW, OWNER_SECURITY_INFORMATION, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL, WRITE_OWNER,
};

use crate::files::windows_path;
use crate::search::is_reparse_point;

pub(crate) struct LocalAllocation(pub *mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(self.0) };
        }
    }
}

pub(crate) fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let value: Vec<_> = value.encode_wide().collect();
    if value.contains(&0) {
        return Err(invalid("path or account name contains NUL"));
    }
    Ok(value.into_iter().chain([0]).collect())
}

pub(crate) fn win32(status: u32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

pub(crate) struct Descriptor {
    memory: LocalAllocation,
    pub owner: PSID,
    pub group: PSID,
    pub dacl: *mut ACL,
}

impl Descriptor {
    pub fn read(file: &File, flags: u32) -> io::Result<Self> {
        let mut descriptor = Self {
            memory: LocalAllocation(null_mut()),
            owner: null_mut(),
            group: null_mut(),
            dacl: null_mut(),
        };
        win32(unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                flags,
                &mut descriptor.owner,
                &mut descriptor.group,
                &mut descriptor.dacl,
                null_mut(),
                &mut descriptor.memory.0,
            )
        })?;
        Ok(descriptor)
    }

    pub fn raw(&self) -> *mut c_void {
        self.memory.0
    }
}

pub(crate) enum Sid {
    Literal(LocalAllocation),
    Account(Vec<u32>),
}

impl Sid {
    pub fn resolve(name: &str) -> io::Result<Self> {
        let wide = wide(OsStr::new(name))?;
        if name.starts_with("S-1-") {
            let mut sid = LocalAllocation(null_mut());
            if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid.0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(Self::Literal(sid));
        }
        if name.starts_with('+') || name.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid("use a Windows account name or SID"));
        }
        let mut sid_bytes = 0;
        let mut domain_chars = 0;
        let mut account_type = 0;
        unsafe {
            LookupAccountNameW(
                null(),
                wide.as_ptr(),
                null_mut(),
                &mut sid_bytes,
                null_mut(),
                &mut domain_chars,
                &mut account_type,
            );
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || sid_bytes == 0 {
            return Err(error);
        }
        let mut sid = vec![0_u32; (sid_bytes as usize).div_ceil(4)];
        let mut domain = vec![0_u16; domain_chars as usize];
        if unsafe {
            LookupAccountNameW(
                null(),
                wide.as_ptr(),
                sid.as_mut_ptr().cast(),
                &mut sid_bytes,
                domain.as_mut_ptr(),
                &mut domain_chars,
                &mut account_type,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self::Account(sid))
    }

    pub fn raw(&self) -> PSID {
        match self {
            Self::Literal(sid) => sid.0,
            Self::Account(sid) => sid.as_ptr().cast_mut().cast(),
        }
    }
}

pub(crate) fn open_security(path: &Path, access: u32, follow: bool) -> io::Result<File> {
    let follow = if follow {
        0
    } else {
        FILE_FLAG_OPEN_REPARSE_POINT
    };
    OpenOptions::new()
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | follow)
        .access_mode(access)
        .open(path)
}

pub fn chmod(arguments: &[OsString], output: &mut dyn Write, errors: &mut dyn Write) -> i32 {
    run(
        "chmod",
        arguments,
        output,
        errors,
        |options, output, errors| {
            let reference = options
                .reference
                .as_ref()
                .map(|path| fs::metadata(path).map(|meta| mode(&meta)))
                .transpose()?;
            let spec = options.spec.as_deref().unwrap_or_default();
            if reference.is_none() && crate::file_modes::parse(spec, 0o644, false).is_none() {
                return Err(invalid(format!("invalid mode: '{spec}'")));
            }
            visit(options, "chmod", output, errors, |path, child| {
                let metadata = fs::symlink_metadata(path)?;
                if child && is_reparse_point(&metadata) {
                    return Ok(Change::Skipped);
                }
                let metadata = if is_reparse_point(&metadata) {
                    fs::metadata(path)?
                } else {
                    metadata
                };
                let old = mode(&metadata);
                let new = reference.unwrap_or_else(|| {
                    crate::file_modes::parse(spec, old, metadata.is_dir())
                        .expect("mode was validated")
                });
                if new == old {
                    return Ok(Change::Unchanged);
                }
                if (old ^ new) & !0o200 != 0 || metadata.is_dir() {
                    return Err(invalid(
                        "Windows chmod supports changing the owner write bit of regular files",
                    ));
                }
                crate::windows_attributes::update_readonly(path, &metadata, new & 0o200 == 0)?;
                Ok(Change::Changed)
            })
        },
    )
}

pub fn ownership(
    command: &str,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    run(
        command,
        arguments,
        output,
        errors,
        |options, output, errors| {
            let group_only = command == "chgrp";
            let both = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION;
            let reference = options
                .reference
                .as_ref()
                .map(|path| Descriptor::read(&open_security(path, READ_CONTROL, true)?, both))
                .transpose()?;
            let spec = options.spec.as_deref().unwrap_or_default();
            let (owner, group) = if group_only {
                ("", spec)
            } else {
                spec.split_once(':').unwrap_or((spec, ""))
            };
            if !group_only && spec.ends_with(':') && !owner.is_empty() {
                return Err(invalid("specify the Windows primary group explicitly"));
            }
            let owner = (!owner.is_empty())
                .then(|| Sid::resolve(owner))
                .transpose()?;
            let group = (!group.is_empty())
                .then(|| Sid::resolve(group))
                .transpose()?;
            let owner = reference
                .as_ref()
                .map(|reference| reference.owner)
                .or_else(|| owner.as_ref().map(Sid::raw));
            let group = reference
                .as_ref()
                .map(|reference| reference.group)
                .or_else(|| group.as_ref().map(Sid::raw));
            let owner = if group_only { None } else { owner };
            visit(options, command, output, errors, |path, child| {
                let meta = fs::symlink_metadata(path)?;
                if child && is_reparse_point(&meta) {
                    return Ok(Change::Skipped);
                }
                let requested = (if owner.is_some() {
                    OWNER_SECURITY_INFORMATION
                } else {
                    0
                }) | (if group.is_some() {
                    GROUP_SECURITY_INFORMATION
                } else {
                    0
                });
                if requested == 0 {
                    return Ok(Change::Unchanged);
                }
                let file = open_security(path, READ_CONTROL, options.dereference)?;
                let current = Descriptor::read(&file, requested)?;
                let owner_changed = owner.is_some_and(|sid| !same_sid(sid, current.owner));
                let group_changed = group.is_some_and(|sid| !same_sid(sid, current.group));
                if !owner_changed && !group_changed {
                    return Ok(Change::Unchanged);
                }
                let flags = (if owner_changed {
                    OWNER_SECURITY_INFORMATION
                } else {
                    0
                }) | (if group_changed {
                    GROUP_SECURITY_INFORMATION
                } else {
                    0
                });
                let file = open_security(path, WRITE_OWNER, options.dereference)?;
                win32(unsafe {
                    SetSecurityInfo(
                        file.as_raw_handle(),
                        SE_FILE_OBJECT,
                        flags,
                        owner.unwrap_or(null_mut()),
                        group.unwrap_or(null_mut()),
                        null(),
                        null(),
                    )
                })?;
                Ok(Change::Changed)
            })
        },
    )
}

fn same_sid(left: PSID, right: PSID) -> bool {
    left == right || (!left.is_null() && !right.is_null() && unsafe { EqualSid(left, right) } != 0)
}

fn mode(metadata: &fs::Metadata) -> u32 {
    let base = if metadata.is_dir() { 0o555 } else { 0o444 };
    if metadata.permissions().readonly() {
        base
    } else {
        base | 0o200
    }
}

struct Options {
    files: Vec<PathBuf>,
    spec: Option<String>,
    reference: Option<PathBuf>,
    recursive: bool,
    dereference: bool,
    verbose: bool,
    changes: bool,
    quiet: bool,
}

impl Options {
    fn parse(command: &str, arguments: &[OsString]) -> io::Result<Self> {
        let mut options = Self {
            files: Vec::new(),
            spec: None,
            reference: None,
            recursive: false,
            dereference: true,
            verbose: false,
            changes: false,
            quiet: false,
        };
        let mut operands = Vec::new();
        let mut flags = true;
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().unwrap_or_default();
            if flags && text == "--" {
                flags = false;
            } else if flags && matches!(text, "-R" | "--recursive") {
                options.recursive = true;
            } else if flags && matches!(text, "-v" | "--verbose") {
                options.verbose = true;
            } else if flags && matches!(text, "-c" | "--changes") {
                options.changes = true;
            } else if flags && matches!(text, "-f" | "--quiet" | "--silent") {
                options.quiet = true;
            } else if flags && command != "chmod" && matches!(text, "-h" | "--no-dereference") {
                options.dereference = false;
            } else if flags && command != "chmod" && text == "--dereference" {
                options.dereference = true;
            } else if flags && matches!(text, "--reference") {
                let path = arguments
                    .next()
                    .ok_or_else(|| invalid("--reference requires a file"))?;
                options.reference = Some(windows_path(path));
            } else if flags && let Some(path) = text.strip_prefix("--reference=") {
                options.reference = Some(windows_path(OsStr::new(path)));
            } else if flags
                && text.starts_with('-')
                && text != "-"
                && !(command == "chmod"
                    && operands.is_empty()
                    && crate::file_modes::parse(text, 0o644, false).is_some())
            {
                return Err(invalid(format!("unrecognized option '{text}'")));
            } else {
                operands.push(argument);
            }
        }
        if options.reference.is_none() && !operands.is_empty() {
            options.spec = Some(operands.remove(0).to_string_lossy().into_owned());
        }
        if operands.is_empty() {
            return Err(invalid("missing file operand"));
        }
        if command == "chgrp" && options.spec.as_deref() == Some("") {
            return Err(invalid("missing group name"));
        }
        options.files = operands
            .into_iter()
            .map(|file| windows_path(file))
            .collect();
        Ok(options)
    }
}

fn run(
    command: &str,
    args: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    execute: impl FnOnce(&Options, &mut dyn Write, &mut dyn Write) -> io::Result<i32>,
) -> i32 {
    if args == ["--help"] {
        return i32::from(writeln!(output, "Usage: {command} [OPTION]... VALUE FILE...").is_err());
    }
    if args == ["--version"] {
        return i32::from(
            writeln!(output, "{command} (wbash {})", env!("CARGO_PKG_VERSION")).is_err(),
        );
    }
    match Options::parse(command, args).and_then(|options| execute(&options, output, errors)) {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(errors, "{command}: {error}");
            1
        }
    }
}

enum Change {
    Changed,
    Unchanged,
    Skipped,
}

fn visit(
    options: &Options,
    command: &str,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    mut change: impl FnMut(&Path, bool) -> io::Result<Change>,
) -> io::Result<i32> {
    let mut pending: Vec<_> = options
        .files
        .iter()
        .rev()
        .map(|path| (path.clone(), false))
        .collect();
    let mut status = 0;
    while let Some((path, child)) = pending.pop() {
        let result = change(&path, child).and_then(|change| {
            if options.recursive
                && let Ok(metadata) = fs::symlink_metadata(&path)
                && metadata.is_dir()
                && !is_reparse_point(&metadata)
            {
                for entry in fs::read_dir(&path)? {
                    pending.push((entry?.path(), true));
                }
            }
            Ok(change)
        });
        match result {
            Ok(Change::Changed) if options.verbose || options.changes => {
                writeln!(output, "{command}: changed '{}'", path.display())?;
            }
            Ok(Change::Unchanged) if options.verbose => {
                writeln!(output, "{command}: retained '{}'", path.display())?;
            }
            Ok(_) => {}
            Err(error) => {
                if !options.quiet {
                    writeln!(errors, "{command}: '{}': {error}", path.display())?;
                }
                status = 1;
            }
        }
    }
    Ok(status)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
