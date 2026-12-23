use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::mem::{offset_of, size_of};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Security::{
    EqualSid, GROUP_SECURITY_INFORMATION, GetSidSubAuthority, GetSidSubAuthorityCount,
    GetTokenInformation, LookupAccountNameW, OWNER_SECURITY_INFORMATION, PSID, SID_AND_ATTRIBUTES,
    SidTypeUser, TOKEN_GROUPS, TOKEN_PRIMARY_GROUP, TOKEN_QUERY, TOKEN_USER, TokenGroups,
    TokenPrimaryGroup, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
use windows_sys::Win32::System::SystemServices::{SE_GROUP_ENABLED, SE_GROUP_LOGON_ID};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::windows_metadata::{Account, account};

const HELP: &str = "id - display Windows account and group identities\n\nUsage: id [OPTION]... [USER]\n\nWith no options, print the current account and enabled groups. Windows numeric\nIDs are the final components of security identifiers (RIDs).\n\n  -u, --user       print the user ID\n  -g, --group      print the primary group ID\n  -G, --groups     print the primary and enabled group IDs\n  -n, --name       print names instead of numeric IDs with -u, -g or -G\n  -r, --real       use the real ID for the Windows token\n  -z, --zero       separate IDs with NUL bytes instead of spaces or newline\n  -a              ignored for compatibility\n      --help      display this help\n      --version   display version information\n\nOther accounts can be queried with -u. Group membership requires a token.\n\nExamples\n  id\n  id -un\n  id -G\n  id -un USER\n";

#[derive(Default)]
struct Options {
    selection: Option<char>,
    names: bool,
    real: bool,
    zero: bool,
    user: Option<OsString>,
}

struct TokenBuffer {
    words: Vec<usize>,
    length: usize,
}

pub(crate) fn shell_ids() -> io::Result<(u32, Vec<u32>)> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let user = TokenBuffer::read(&token, TokenUser)?;
    let user_sid = unsafe { (*user.pointer::<TOKEN_USER>()).User.Sid };
    let user_id = sid_number(user_sid).ok_or_else(|| io::Error::other("invalid user SID"))?;
    let primary = TokenBuffer::read(&token, TokenPrimaryGroup)?;
    let primary_sid = unsafe { (*primary.pointer::<TOKEN_PRIMARY_GROUP>()).PrimaryGroup };
    let groups = TokenBuffer::read(&token, TokenGroups)?;
    let group_info = groups.pointer::<TOKEN_GROUPS>();
    let count = unsafe { (*group_info).GroupCount as usize };
    if offset_of!(TOKEN_GROUPS, Groups) + count * size_of::<SID_AND_ATTRIBUTES>() > groups.length {
        return Err(io::Error::other("invalid Windows token group information"));
    }
    let entries = unsafe { std::slice::from_raw_parts((*group_info).Groups.as_ptr(), count) };
    let mut sids = vec![primary_sid];
    for entry in entries {
        if entry.Attributes & SE_GROUP_ENABLED as u32 != 0
            && entry.Attributes & SE_GROUP_LOGON_ID as u32 != SE_GROUP_LOGON_ID as u32
            && !sids
                .iter()
                .any(|sid| unsafe { EqualSid(*sid, entry.Sid) } != 0)
        {
            sids.push(entry.Sid);
        }
    }
    let group_ids = sids.into_iter().filter_map(sid_number).collect();
    Ok((user_id, group_ids))
}

fn sid_number(sid: PSID) -> Option<u32> {
    if sid.is_null() {
        return None;
    }
    let count = unsafe { *GetSidSubAuthorityCount(sid) };
    (count != 0).then(|| unsafe { *GetSidSubAuthority(sid, u32::from(count - 1)) })
}

pub(crate) fn file_matches_current_identity(path: &Path, group: bool) -> bool {
    let matches = || -> io::Result<bool> {
        let file = crate::windows_permissions::open_security(path, READ_CONTROL, true)?;
        let descriptor = crate::windows_permissions::Descriptor::read(
            &file,
            if group {
                GROUP_SECURITY_INFORMATION
            } else {
                OWNER_SECURITY_INFORMATION
            },
        )?;
        let mut token = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let identity =
            TokenBuffer::read(&token, if group { TokenPrimaryGroup } else { TokenUser })?;
        let current = if group {
            unsafe { (*identity.pointer::<TOKEN_PRIMARY_GROUP>()).PrimaryGroup }
        } else {
            unsafe { (*identity.pointer::<TOKEN_USER>()).User.Sid }
        };
        let owner = if group {
            descriptor.group
        } else {
            descriptor.owner
        };
        Ok(!owner.is_null() && unsafe { EqualSid(owner, current) } != 0)
    };
    matches().unwrap_or(false)
}

impl TokenBuffer {
    fn read(token: &OwnedHandle, class: i32) -> io::Result<Self> {
        let mut length = 0;
        unsafe {
            GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut length);
        }
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut words = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                class,
                words.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            words,
            length: length as usize,
        })
    }

    fn pointer<T>(&self) -> *const T {
        self.words.as_ptr().cast()
    }
}

pub fn id(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments.iter().any(|argument| argument == "--help") {
        return if output.write_all(HELP.as_bytes()).is_ok() {
            0
        } else {
            1
        };
    }
    if arguments.len() == 1 && arguments[0] == "--version" {
        return if writeln!(output, "id (wbash) {}", env!("CARGO_PKG_VERSION")).is_ok() {
            0
        } else {
            1
        };
    }
    let result = parse(arguments).and_then(|options| render(&options));
    match result {
        Ok(text) => {
            if output.write_all(text.as_bytes()).is_ok() {
                0
            } else {
                1
            }
        }
        Err(message) => {
            let _ = writeln!(errors, "id: {message}");
            1
        }
    }
}

fn parse(arguments: &[OsString]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut operands = false;
    for argument in arguments {
        let text = argument.to_str().ok_or("invalid option encoding")?;
        if !operands && text == "--" {
            operands = true;
            continue;
        }
        let flags = if !operands && text.starts_with("--") {
            match text {
                "--user" => "u",
                "--group" => "g",
                "--groups" => "G",
                "--name" => "n",
                "--real" => "r",
                "--zero" => "z",
                _ => return Err(format!("unrecognized option '{text}'")),
            }
        } else if !operands && text.starts_with('-') && text.len() > 1 {
            &text[1..]
        } else {
            operands = true;
            if options.user.replace(argument.clone()).is_some() {
                return Err("extra operand".into());
            }
            continue;
        };
        for flag in flags.chars() {
            match flag {
                'u' | 'g' | 'G' => {
                    if options
                        .selection
                        .replace(flag)
                        .is_some_and(|previous| previous != flag)
                    {
                        return Err("cannot print user, group and groups together".into());
                    }
                }
                'n' => options.names = true,
                'r' => options.real = true,
                'z' => options.zero = true,
                'a' => (),
                _ => return Err(format!("invalid option -- '{flag}'")),
            }
        }
    }
    if options.selection.is_none() && (options.names || options.real || options.zero) {
        return Err("-n, -r and -z require -u, -g or -G".into());
    }
    Ok(options)
}

fn render(options: &Options) -> Result<String, String> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let user = TokenBuffer::read(&token, TokenUser).map_err(|error| error.to_string())?;
    let current = unsafe { (*user.pointer::<TOKEN_USER>()).User.Sid };
    let requested = options.user.as_ref().map(lookup_user).transpose()?;
    let requested_sid = requested.as_ref().map(|words| words.as_ptr() as PSID);
    let user_sid = requested_sid.unwrap_or(current);
    let same_user = unsafe { EqualSid(current, user_sid) } != 0;
    let user_account = account(user_sid);
    if options.selection == Some('u') {
        return Ok(format!(
            "{}{}",
            identity(&user_account, options.names)?,
            terminator(options)
        ));
    }
    if !same_user {
        return Err("group information for another account requires a Windows logon token".into());
    }
    let primary =
        TokenBuffer::read(&token, TokenPrimaryGroup).map_err(|error| error.to_string())?;
    let primary_sid = unsafe { (*primary.pointer::<TOKEN_PRIMARY_GROUP>()).PrimaryGroup };
    let primary_account = account(primary_sid);
    if options.selection == Some('g') {
        return Ok(format!(
            "{}{}",
            identity(&primary_account, options.names)?,
            terminator(options)
        ));
    }
    let groups = TokenBuffer::read(&token, TokenGroups).map_err(|error| error.to_string())?;
    let group_info = groups.pointer::<TOKEN_GROUPS>();
    let count = unsafe { (*group_info).GroupCount as usize };
    if offset_of!(TOKEN_GROUPS, Groups) + count * size_of::<SID_AND_ATTRIBUTES>() > groups.length {
        return Err("invalid Windows token group information".into());
    }
    let entries = unsafe { std::slice::from_raw_parts((*group_info).Groups.as_ptr(), count) };
    let mut sids = vec![primary_sid];
    for entry in entries {
        if entry.Attributes & SE_GROUP_ENABLED as u32 == 0
            || entry.Attributes & SE_GROUP_LOGON_ID as u32 == SE_GROUP_LOGON_ID as u32
            || sids
                .iter()
                .any(|sid| unsafe { EqualSid(*sid, entry.Sid) } != 0)
        {
            continue;
        }
        sids.push(entry.Sid);
    }
    let accounts: Vec<_> = sids.into_iter().map(account).collect();
    if options.selection == Some('G') {
        let values = accounts
            .iter()
            .map(|group| identity(group, options.names))
            .collect::<Result<Vec<_>, _>>()?;
        let separator = if options.zero { "\0" } else { " " };
        return Ok(format!("{}{}", values.join(separator), terminator(options)));
    }
    let describe = |entry: &Account| -> Result<String, String> {
        let number = identity(entry, false)?;
        Ok(match &entry.name {
            Some(name) => format!("{number}({name})"),
            None => number,
        })
    };
    let groups = accounts
        .iter()
        .map(describe)
        .collect::<Result<Vec<_>, _>>()?
        .join(",");
    Ok(format!(
        "uid={} gid={} groups={groups}\n",
        describe(&user_account)?,
        describe(&primary_account)?
    ))
}

fn identity(account: &Account, names: bool) -> Result<String, String> {
    if names {
        account
            .name
            .clone()
            .ok_or_else(|| "cannot find name for Windows SID".into())
    } else {
        account
            .id
            .map(|id| id.to_string())
            .ok_or_else(|| "cannot project Windows SID to a numeric ID".into())
    }
}

fn terminator(options: &Options) -> char {
    if options.zero { '\0' } else { '\n' }
}

fn lookup_user(name: &OsString) -> Result<Vec<usize>, String> {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<_> = name.encode_wide().chain(Some(0)).collect();
    let mut length = 0;
    let mut domain_length = 0;
    let mut kind = 0;
    unsafe {
        LookupAccountNameW(
            null(),
            wide.as_ptr(),
            null_mut(),
            &mut length,
            null_mut(),
            &mut domain_length,
            &mut kind,
        );
    }
    if length == 0 {
        return Err(format!("no such user: {}", name.to_string_lossy()));
    }
    let mut words = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    let mut domain = vec![0u16; domain_length as usize];
    if unsafe {
        LookupAccountNameW(
            null(),
            wide.as_ptr(),
            words.as_mut_ptr().cast(),
            &mut length,
            domain.as_mut_ptr(),
            &mut domain_length,
            &mut kind,
        )
    } == 0
        || kind != SidTypeUser
    {
        return Err(format!("no such user: {}", name.to_string_lossy()));
    }
    Ok(words)
}
