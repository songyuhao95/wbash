use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetSecurityInfo,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION_DS, AddAccessAllowedAce, AddAce,
    DACL_SECURITY_INFORMATION, EqualSid, GROUP_SECURITY_INFORMATION, GetAce, GetLengthSid,
    GetSecurityDescriptorControl, GetSecurityDescriptorDacl, INHERIT_ONLY_ACE, INHERITED_ACE,
    InitializeAcl, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID,
    SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_APPEND_DATA, FILE_EXECUTE, FILE_READ_DATA, FILE_WRITE_DATA, READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

use crate::files::windows_path;
use crate::windows_metadata::account;
use crate::windows_permissions::{Descriptor, LocalAllocation, Sid, open_security, wide, win32};

const DETAILS: u32 =
    DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION;
const READ: u32 = FILE_READ_DATA;
const WRITE: u32 = FILE_WRITE_DATA | FILE_APPEND_DATA;
const EXECUTE: u32 = FILE_EXECUTE;
const EVERYONE: &str = "S-1-1-0";

enum Edit {
    Set { who: Who, mask: u32 },
    Remove(Who),
}

enum Who {
    Owner,
    Group,
    Other,
    Named(Sid),
}

impl Who {
    fn sid(&self, descriptor: &Descriptor, everyone: &Sid) -> PSID {
        match self {
            Self::Owner => descriptor.owner,
            Self::Group => descriptor.group,
            Self::Other => everyone.raw(),
            Self::Named(sid) => sid.raw(),
        }
    }
}

#[derive(Default)]
struct Options {
    files: Vec<PathBuf>,
    edits: Vec<Edit>,
    sddl: bool,
    replacement: Option<LocalAllocation>,
    no_headers: bool,
    numeric: bool,
    access_only: bool,
    omit_base: bool,
    no_follow: bool,
    recursive: bool,
    preview: bool,
}

impl Options {
    fn parse(arguments: &[OsString], writing: bool) -> io::Result<Self> {
        let mut options = Self::default();
        let mut flags = true;
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().unwrap_or_default();
            if flags && text == "--" {
                flags = false;
            } else if flags && matches!(text, "-R" | "--recursive") {
                options.recursive = true;
            } else if flags && matches!(text, "-P" | "--physical") {
                options.no_follow = true;
            } else if flags && writing && text == "--test" {
                options.preview = true;
            } else if flags && !writing && matches!(text, "-c" | "--omit-header") {
                options.no_headers = true;
            } else if flags && !writing && matches!(text, "-n" | "--numeric") {
                options.numeric = true;
            } else if flags && !writing && matches!(text, "-a" | "--access") {
                options.access_only = true;
            } else if flags && !writing && matches!(text, "-s" | "--skip-base") {
                options.omit_base = true;
            } else if flags && !writing && text == "--windows-sddl" {
                options.sddl = true;
            } else if flags && text.starts_with('-') {
                let (name, inline) = text
                    .split_once('=')
                    .map_or((text, None), |(key, value)| (key, Some(value)));
                if !writing
                    || !matches!(
                        name,
                        "-m" | "--modify" | "-x" | "--remove" | "--windows-sddl"
                    )
                {
                    return Err(invalid(format!("unrecognized option '{text}'")));
                }
                let value = inline
                    .or_else(|| arguments.next().and_then(|argument| argument.to_str()))
                    .ok_or_else(|| invalid(format!("option '{name}' requires an argument")))?;
                if name == "--windows-sddl" {
                    if options.replacement.is_some() {
                        return Err(invalid("specify one Windows DACL"));
                    }
                    let mut descriptor = LocalAllocation(null_mut());
                    let text = wide(OsStr::new(value))?;
                    check(unsafe {
                        ConvertStringSecurityDescriptorToSecurityDescriptorW(
                            text.as_ptr(),
                            SDDL_REVISION_1,
                            &mut descriptor.0,
                            null_mut(),
                        )
                    })?;
                    options.replacement = Some(descriptor);
                } else {
                    let remove = matches!(name, "-x" | "--remove");
                    for item in value.split(',') {
                        options.edits.push(parse_edit(item, remove)?);
                    }
                }
            } else {
                options.files.push(windows_path(argument));
            }
        }
        if options.files.is_empty() {
            return Err(invalid("missing file operand"));
        }
        if writing && options.replacement.is_some() == !options.edits.is_empty() {
            return Err(invalid("specify ACL entries or a Windows DACL"));
        }
        Ok(options)
    }
}

fn parse_edit(text: &str, remove: bool) -> io::Result<Edit> {
    let mut parts = text.split(':');
    let kind = parts.next().unwrap_or_default();
    let name = parts.next().unwrap_or_default();
    let who = match (kind, name) {
        ("u" | "user", "") => Who::Owner,
        ("g" | "group", "") => Who::Group,
        ("o" | "other", "") => Who::Other,
        ("u" | "user" | "g" | "group", name) => Who::Named(Sid::resolve(name)?),
        _ => return Err(invalid("use user, group, or other ACL entries")),
    };
    if remove {
        if parts.next().is_some() || !matches!(who, Who::Named(_)) {
            return Err(invalid("specify a named user or group to remove"));
        }
        return Ok(Edit::Remove(who));
    }
    let mode = parts
        .next()
        .ok_or_else(|| invalid("ACL entry requires permissions"))?;
    if parts.next().is_some() {
        return Err(invalid("invalid ACL entry"));
    }
    let mask = if let Some(mode) = mode.parse::<u8>().ok().filter(|mode| *mode <= 7) {
        (if mode & 4 != 0 { READ } else { 0 })
            | (if mode & 2 != 0 { WRITE } else { 0 })
            | (if mode & 1 != 0 { EXECUTE } else { 0 })
    } else {
        mode.bytes().try_fold(0, |mask, byte| {
            Ok::<_, io::Error>(
                mask | match byte {
                    b'r' => READ,
                    b'w' => WRITE,
                    b'x' => EXECUTE,
                    b'-' => 0,
                    _ => return Err(invalid("ACL permissions must use r, w, x, or -")),
                },
            )
        })?
    };
    Ok(Edit::Set { who, mask })
}

pub fn run(
    command: &str,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments == ["--help"] {
        return i32::from(writeln!(output, "Usage: {command} [OPTION]... FILE...").is_err());
    }
    if arguments == ["--version"] {
        return i32::from(
            writeln!(output, "{command} (wbash {})", env!("CARGO_PKG_VERSION")).is_err(),
        );
    }
    let writing = command == "setfacl";
    match Options::parse(arguments, writing)
        .and_then(|options| visit(command, &options, writing, output, errors))
    {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(errors, "{command}: {error}");
            1
        }
    }
}

fn visit(
    command: &str,
    options: &Options,
    writing: bool,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let everyone = Sid::resolve(EVERYONE)?;
    let mut pending: Vec<_> = options.files.iter().rev().cloned().collect();
    let mut status = 0;
    while let Some(path) = pending.pop() {
        let result = path.symlink_metadata().and_then(|metadata| {
            let link = crate::search::is_reparse_point(&metadata);
            if options.recursive && metadata.is_dir() && !link {
                for entry in std::fs::read_dir(&path)? {
                    pending.push(entry?.path());
                }
            }
            if writing {
                let access = READ_CONTROL | if options.preview { 0 } else { WRITE_DAC };
                let file = open_security(&path, access, !options.no_follow)?;
                let descriptor = Descriptor::read(&file, DETAILS)?;
                let (acl, flags, _storage) = if let Some(replacement) = &options.replacement {
                    let (acl, flags) = replacement_acl(replacement.0)?;
                    (acl, flags, Vec::new())
                } else {
                    let mut acl = edited_acl(&descriptor, &options.edits, &everyone)?;
                    (acl.as_mut_ptr().cast(), DACL_SECURITY_INFORMATION, acl)
                };
                if options.preview {
                    let text = sddl_acl(acl)?;
                    return writeln!(output, "{}: {text}", path.display());
                }
                win32(unsafe {
                    SetSecurityInfo(
                        file.as_raw_handle(),
                        SE_FILE_OBJECT,
                        flags,
                        null_mut(),
                        null_mut(),
                        acl,
                        null(),
                    )
                })
            } else {
                let file = open_security(&path, READ_CONTROL, !options.no_follow)?;
                let descriptor = Descriptor::read(&file, DETAILS)?;
                if options.sddl {
                    writeln!(output, "{}", sddl(descriptor.raw())?)
                } else {
                    print_acl(&path, &descriptor, options, &everyone, output)
                }
            }
        });
        if let Err(error) = result {
            writeln!(errors, "{command}: {}: {error}", path.display())?;
            status = 1;
        }
    }
    Ok(status)
}

fn replacement_acl(descriptor: *mut c_void) -> io::Result<(*mut ACL, u32)> {
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl = null_mut();
    check(unsafe {
        GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
    })?;
    if present == 0 || dacl.is_null() {
        return Err(invalid("a non-null Windows DACL is required"));
    }
    Ok((dacl, dacl_information(descriptor)?))
}

pub(crate) fn copy_dacl(source: &File, destination: &File) -> io::Result<()> {
    let descriptor = match Descriptor::read(source, DACL_SECURITY_INFORMATION) {
        Ok(descriptor) => descriptor,
        Err(error)
            if matches!(
                error.raw_os_error().map(|code| code as u32),
                Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)
            ) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let information = dacl_information(descriptor.raw())?;
    win32(unsafe {
        SetSecurityInfo(
            destination.as_raw_handle(),
            SE_FILE_OBJECT,
            information,
            null_mut(),
            null_mut(),
            descriptor.dacl,
            null(),
        )
    })
}

fn dacl_information(descriptor: *mut c_void) -> io::Result<u32> {
    let mut control = 0;
    let mut revision = 0;
    check(unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) })?;
    let inheritance = if control & SE_DACL_PROTECTED != 0 {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    Ok(DACL_SECURITY_INFORMATION | inheritance)
}

fn edited_acl(descriptor: &Descriptor, edits: &[Edit], everyone: &Sid) -> io::Result<Vec<u32>> {
    if descriptor.dacl.is_null() {
        return Err(invalid("use --windows-sddl to replace a null Windows DACL"));
    }
    let mut rules = Vec::new();
    for edit in edits {
        let (sid, mask) = match edit {
            Edit::Set { who, mask } => (who.sid(descriptor, everyone), Some(*mask)),
            Edit::Remove(who) => (who.sid(descriptor, everyone), None),
        };
        if sid.is_null() {
            return Err(invalid(
                "the selected owner or primary group is unavailable",
            ));
        }
        if let Some((_, previous)) = rules.iter_mut().find(|(previous, _)| same(*previous, sid)) {
            *previous = mask;
        } else {
            rules.push((sid, mask));
        }
    }
    let aces = aces(descriptor.dacl)?;
    let mut size = size_of::<ACL>();
    for ace in &aces {
        size += header(*ace).AceSize as usize;
    }
    for (sid, mask) in &rules {
        if mask.is_some() {
            size += size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>()
                + unsafe { GetLengthSid(*sid) } as usize;
        }
    }
    if size > u16::MAX as usize {
        return Err(invalid("Windows ACL is too large"));
    }
    let mut storage = vec![0_u32; size.div_ceil(4)];
    let acl = storage.as_mut_ptr().cast();
    check(unsafe { InitializeAcl(acl, size as u32, ACL_REVISION_DS) })?;
    for ace in aces
        .iter()
        .filter(|ace| header(**ace).AceFlags as u32 & INHERITED_ACE == 0)
    {
        if header(*ace).AceFlags == 0
            && let Some((sid, existing)) = allow(*ace)
            && let Some((_, mask)) = rules.iter_mut().find(|(account, _)| same(*account, sid))
        {
            if let Some(mask) = mask {
                *mask |= existing & !(READ | WRITE | EXECUTE);
            }
            continue;
        }
        copy_ace(acl, *ace)?;
    }
    for &(sid, mask) in &rules {
        if let Some(mask) = mask {
            check(unsafe { AddAccessAllowedAce(acl, ACL_REVISION_DS, mask, sid) })?;
        }
    }
    for ace in aces
        .into_iter()
        .filter(|ace| header(*ace).AceFlags as u32 & INHERITED_ACE != 0)
        .filter(|ace| {
            allow(*ace).is_none_or(|(sid, _)| !rules.iter().any(|(edited, _)| same(*edited, sid)))
        })
    {
        copy_ace(acl, ace)?;
    }
    Ok(storage)
}

fn aces(acl: *const ACL) -> io::Result<Vec<*mut c_void>> {
    if acl.is_null() {
        return Ok(Vec::new());
    }
    let count = unsafe { (*acl).AceCount };
    let mut aces = Vec::with_capacity(count as usize);
    for index in 0..u32::from(count) {
        let mut ace = null_mut();
        check(unsafe { GetAce(acl, index, &mut ace) })?;
        aces.push(ace);
    }
    Ok(aces)
}

fn header(ace: *mut c_void) -> ACE_HEADER {
    unsafe { *ace.cast::<ACE_HEADER>() }
}

fn allow(ace: *mut c_void) -> Option<(PSID, u32)> {
    if header(ace).AceType as u32 == ACCESS_ALLOWED_ACE_TYPE {
        let body = ace.cast::<ACCESS_ALLOWED_ACE>();
        unsafe {
            Some((
                std::ptr::addr_of_mut!((*body).SidStart).cast(),
                (*body).Mask,
            ))
        }
    } else {
        None
    }
}

fn copy_ace(acl: *mut ACL, ace: *mut c_void) -> io::Result<()> {
    check(unsafe {
        AddAce(
            acl,
            ACL_REVISION_DS,
            u32::MAX,
            ace,
            header(ace).AceSize as u32,
        )
    })
}

fn same(left: PSID, right: PSID) -> bool {
    left == right || (!left.is_null() && !right.is_null() && unsafe { EqualSid(left, right) } != 0)
}

fn print_acl(
    path: &Path,
    descriptor: &Descriptor,
    options: &Options,
    everyone: &Sid,
    output: &mut dyn Write,
) -> io::Result<()> {
    let mut owner = 0;
    let mut group = 0;
    let mut other = 0;
    let mut named = Vec::new();
    let aces = aces(descriptor.dacl)?;
    let explicit_sids = aces
        .iter()
        .filter(|ace| header(**ace).AceFlags as u32 & INHERITED_ACE == 0)
        .filter_map(|ace| allow(*ace).map(|(sid, _)| sid))
        .collect::<Vec<_>>();
    for ace in aces {
        if header(ace).AceFlags as u32 & INHERIT_ONLY_ACE != 0 {
            continue;
        }
        let Some((sid, mask)) = allow(ace) else {
            continue;
        };
        if header(ace).AceFlags as u32 & INHERITED_ACE != 0
            && explicit_sids.iter().any(|explicit| same(*explicit, sid))
        {
            continue;
        }
        if same(sid, descriptor.owner) {
            owner |= mask;
        } else if same(sid, descriptor.group) {
            group |= mask;
        } else if same(sid, everyone.raw()) {
            other |= mask;
        } else if let Some((_, previous)) = named.iter_mut().find(|(old, _)| same(sid, *old)) {
            *previous |= mask;
        } else {
            named.push((sid, mask));
        }
    }
    if descriptor.dacl.is_null() {
        owner = READ | WRITE | EXECUTE;
        group = owner;
        other = owner;
    }
    if options.omit_base && named.is_empty() {
        return Ok(());
    }
    if !options.no_headers {
        writeln!(
            output,
            "# file: {}",
            path.to_string_lossy().replace('\\', "/")
        )?;
        writeln!(
            output,
            "# owner: {}",
            account_name(descriptor.owner, options.numeric)?
        )?;
        writeln!(
            output,
            "# group: {}",
            account_name(descriptor.group, options.numeric)?
        )?;
    }
    let _ = options.access_only;
    writeln!(output, "user::{}", permissions(owner))?;
    for (sid, mask) in named {
        writeln!(
            output,
            "user:{}:{}",
            account_name(sid, options.numeric)?,
            permissions(mask)
        )?;
    }
    writeln!(output, "group::{}", permissions(group))?;
    writeln!(output, "other::{}\n", permissions(other))
}

fn account_name(sid: PSID, numeric: bool) -> io::Result<String> {
    if sid.is_null() {
        return Ok("-".into());
    }
    if !numeric && let Some(name) = account(sid).name {
        return Ok(name);
    }
    let mut text = LocalAllocation(null_mut());
    check(unsafe { ConvertSidToStringSidW(sid, (&mut text.0 as *mut *mut c_void).cast()) })?;
    local_string(&text)
}

fn permissions(mask: u32) -> String {
    [(READ, 'r'), (WRITE, 'w'), (EXECUTE, 'x')]
        .into_iter()
        .map(|(bit, symbol)| {
            if mask & bit != 0 || mask & 0x10000000 != 0 {
                symbol
            } else {
                '-'
            }
        })
        .collect()
}

fn sddl(descriptor: *mut c_void) -> io::Result<String> {
    let mut text = LocalAllocation(null_mut());
    check(unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            (&mut text.0 as *mut *mut c_void).cast(),
            null_mut(),
        )
    })?;
    local_string(&text)
}

fn sddl_acl(acl: *mut ACL) -> io::Result<String> {
    use windows_sys::Win32::Security::{
        InitializeSecurityDescriptor, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
    };
    let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let pointer = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
    check(unsafe { InitializeSecurityDescriptor(pointer, 1) })?;
    check(unsafe { SetSecurityDescriptorDacl(pointer, 1, acl, 0) })?;
    sddl(pointer)
}

fn local_string(text: &LocalAllocation) -> io::Result<String> {
    let pointer = text.0.cast::<u16>();
    if pointer.is_null() {
        return Err(invalid("Windows returned no text"));
    }
    let mut length = 0;
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    Ok(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(pointer, length)
    }))
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
